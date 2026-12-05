// SPDX-License-Identifier: MIT
//! Which protocol generation a running server speaks, and which features it
//! has.
//!
//! [`PROTOCOL_VERSION`] is the generation. Within one generation requests and
//! replies only grow, so a client connects to an older or a newer server of
//! its generation and turns off what that server lacks. A server of another
//! generation refuses the client's requests; the client then says which side
//! to update.
//!
//! `hello` is the bootstrap question. It is always framed as generation 1,
//! its shape never changes, and the server answers it whatever the client's
//! generation, so any client can learn any server's generation, release and
//! features. A server from before `hello` rejects it as an unknown request;
//! the client then asks `server_info` for its release and takes its features
//! from [`FEATURES`]' `since` versions.

pub mod previous;

use std::collections::BTreeSet;
use std::io::{BufRead, BufReader, Write};
use std::path::Path;
use std::time::Duration;

use anyhow::{bail, Context, Result};

use crate::control::{
    ControlErrorCode, ControlRequest, ControlResponse, ControlResponseBody, ControlResponseData,
    PROTOCOL_VERSION,
};

/// The generation the bootstrap requests are framed as, whatever the client's
/// own generation.
pub const BOOTSTRAP_GENERATION: u16 = 1;

/// A server feature a client may need to check before using it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Feature {
    /// The name `hello` reports.
    pub name: &'static str,
    /// What a person calls it, for the notice when it is off.
    pub label: &'static str,
    /// The first release whose server has it, for servers from before
    /// `hello`.
    pub since: &'static str,
}

/// A pane's working directory, for the go-to-directory picker.
pub const PANE_DIRECTORY: &str = "pane_directory";

/// The binary pane stream for page clients (`crate::pane_stream`).
pub const PANE_STREAM: &str = "pane_stream";

/// Features this build's server offers that only other clients (a page
/// terminal) look for. They are reported by `hello` alone: no server from
/// before `hello` has them, and the app never asks about them.
pub const OFFERED: &[&str] = &[PANE_STREAM];

/// Every feature this build's server has and its clients check. Add one when
/// a client starts to depend on a request or reply that older servers of
/// this generation lack.
pub const FEATURES: &[Feature] = &[Feature {
    name: PANE_DIRECTORY,
    label: "Go to directory",
    since: "0.3.84",
}];

/// What a client learned about the server it reached.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ServerCompat {
    /// The same generation: use it, and turn off what it lacks.
    Compatible {
        /// Its release, when it said.
        package_version: Option<String>,
        /// The features it has, including names this client does not know.
        features: BTreeSet<String>,
    },
    /// Another generation: none of its requests can be used.
    Mismatch { server_generation: u16 },
}

impl ServerCompat {
    /// Whether the server has `feature`.
    pub fn has(&self, feature: &str) -> bool {
        matches!(self, Self::Compatible { features, .. } if features.contains(feature))
    }

    /// The features this client checks that the server lacks.
    pub fn missing(&self) -> Vec<&'static Feature> {
        FEATURES
            .iter()
            .filter(|feature| !self.has(feature.name))
            .collect()
    }
}

/// The server's answer to `hello`.
pub(crate) fn hello() -> ControlResponseData {
    ControlResponseData::Hello {
        generation: PROTOCOL_VERSION,
        package_version: env!("CARGO_PKG_VERSION").into(),
        features: FEATURES
            .iter()
            .map(|feature| feature.name)
            .chain(OFFERED.iter().copied())
            .map(str::to_owned)
            .collect(),
    }
}

/// The features a server of `package_version` from before `hello` has.
pub fn features_since(package_version: &str) -> BTreeSet<String> {
    let Ok(version) = semver::Version::parse(package_version) else {
        return BTreeSet::new();
    };
    FEATURES
        .iter()
        .filter(|feature| semver::Version::parse(feature.since).is_ok_and(|since| version >= since))
        .map(|feature| feature.name.to_owned())
        .collect()
}

/// What a reply to `hello` says, before any fallback.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HelloReply {
    /// The server answered: this is what it speaks and has.
    Known(ServerCompat),
    /// A server of this generation from before `hello`: ask its release.
    BeforeHello,
}

/// Read the server's reply to `hello`. Its envelope carries the server's own
/// generation, so even a refusal says which generation answered.
pub fn classify_hello(reply: &ControlResponse) -> HelloReply {
    if reply.version != PROTOCOL_VERSION {
        return HelloReply::Known(ServerCompat::Mismatch {
            server_generation: reply.version,
        });
    }
    match &reply.body {
        ControlResponseBody::Ok {
            response:
                ControlResponseData::Hello {
                    generation,
                    package_version,
                    features,
                },
        } => HelloReply::Known(if *generation == PROTOCOL_VERSION {
            ServerCompat::Compatible {
                package_version: Some(package_version.clone()),
                features: features.iter().cloned().collect(),
            }
        } else {
            ServerCompat::Mismatch {
                server_generation: *generation,
            }
        }),
        ControlResponseBody::Error { error }
            if error.code == ControlErrorCode::IncompatibleVersion =>
        {
            HelloReply::Known(ServerCompat::Mismatch {
                server_generation: reply.version,
            })
        }
        _ => HelloReply::BeforeHello,
    }
}

/// The message for a server of another generation, and whether to offer the
/// live update, which only helps when the server is the older side.
pub fn mismatch_message(server_generation: u16) -> (String, bool) {
    if server_generation < PROTOCOL_VERSION {
        (
            format!(
                "The pmux server speaks an older protocol (generation {server_generation}) \
                 than this app (generation {PROTOCOL_VERSION}). Update the pmux server; \
                 sessions keep running."
            ),
            true,
        )
    } else {
        (
            format!(
                "The pmux server speaks a newer protocol (generation {server_generation}) \
                 than this app (generation {PROTOCOL_VERSION}). Update Prismattyc."
            ),
            false,
        )
    }
}

/// Ask the server at `socket` which generation it speaks and which features
/// it has. Blocking and bounded by `timeout` per read; call it off the input
/// and render paths.
pub fn negotiate(socket: &Path, timeout: Duration) -> Result<ServerCompat> {
    let stream = crate::local_socket::connect_timeout(socket, timeout)
        .with_context(|| format!("connect {}", socket.display()))?;
    stream.set_read_timeout(Some(timeout))?;
    stream.set_write_timeout(Some(timeout))?;
    let mut reader = BufReader::new(stream.try_clone()?);
    let mut writer = stream;
    let mut ask = |request: &ControlRequest, request_id: u64| -> Result<ControlResponse> {
        let mut line = serde_json::to_vec(request)?;
        line.push(b'\n');
        writer.write_all(&line)?;
        writer.flush()?;
        loop {
            let mut text = String::new();
            if reader.read_line(&mut text)? == 0 {
                bail!("the pmux server closed the connection");
            }
            let reply: ControlResponse = serde_json::from_str(&text)?;
            // An unknown request is answered with id 0.
            if reply.request_id == request_id || reply.request_id == 0 {
                return Ok(reply);
            }
        }
    };
    let hello = ask(
        &ControlRequest::Hello {
            version: BOOTSTRAP_GENERATION,
            request_id: 1,
        },
        1,
    )?;
    match classify_hello(&hello) {
        HelloReply::Known(compat) => Ok(compat),
        HelloReply::BeforeHello => {
            let info = ask(
                &ControlRequest::ServerInfo {
                    version: BOOTSTRAP_GENERATION,
                    request_id: 2,
                },
                2,
            )?;
            let package_version = match info.body {
                ControlResponseBody::Ok {
                    response:
                        ControlResponseData::ServerInfo {
                            package_version, ..
                        },
                } => Some(package_version),
                _ => None,
            };
            Ok(ServerCompat::Compatible {
                features: package_version
                    .as_deref()
                    .map(features_since)
                    .unwrap_or_default(),
                package_version,
            })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::control::ControlError;

    fn ok(version: u16, response: ControlResponseData) -> ControlResponse {
        ControlResponse {
            version,
            request_id: 1,
            body: ControlResponseBody::Ok { response },
        }
    }

    fn refused(
        version: u16,
        request_id: u64,
        code: ControlErrorCode,
        message: &str,
    ) -> ControlResponse {
        ControlResponse {
            version,
            request_id,
            body: ControlResponseBody::Error {
                error: ControlError::new(code, message),
            },
        }
    }

    #[test]
    fn a_hello_naming_a_feature_this_client_does_not_know_is_still_compatible() {
        let reply = ok(
            PROTOCOL_VERSION,
            ControlResponseData::Hello {
                generation: PROTOCOL_VERSION,
                package_version: "9.9.9".into(),
                features: vec![PANE_DIRECTORY.into(), "teleport_panes".into()],
            },
        );
        // The reply crosses the wire as JSON first.
        let reply: ControlResponse =
            serde_json::from_str(&serde_json::to_string(&reply).unwrap()).unwrap();
        let HelloReply::Known(compat) = classify_hello(&reply) else {
            panic!("a hello reply is known");
        };
        assert!(compat.has(PANE_DIRECTORY));
        assert!(compat.has("teleport_panes"), "kept, not refused");
        assert!(compat.missing().is_empty());
    }

    #[test]
    fn replies_say_which_generation_answered() {
        let before = refused(
            PROTOCOL_VERSION,
            0,
            ControlErrorCode::InvalidJson,
            "unknown variant `hello`",
        );
        assert_eq!(classify_hello(&before), HelloReply::BeforeHello);
        let newer = refused(
            PROTOCOL_VERSION + 1,
            1,
            ControlErrorCode::IncompatibleVersion,
            "protocol 1 is incompatible with 2",
        );
        assert_eq!(
            classify_hello(&newer),
            HelloReply::Known(ServerCompat::Mismatch {
                server_generation: PROTOCOL_VERSION + 1
            })
        );
        let other = ok(
            PROTOCOL_VERSION,
            ControlResponseData::Hello {
                generation: PROTOCOL_VERSION + 1,
                package_version: "2.0.0".into(),
                features: vec![],
            },
        );
        assert_eq!(
            classify_hello(&other),
            HelloReply::Known(ServerCompat::Mismatch {
                server_generation: PROTOCOL_VERSION + 1
            })
        );
    }

    #[test]
    fn a_feature_only_pages_use_never_reads_as_missing_to_the_app() {
        let older = ServerCompat::Compatible {
            package_version: Some("0.3.83".into()),
            features: BTreeSet::new(),
        };
        assert!(older
            .missing()
            .iter()
            .all(|feature| feature.name != PANE_STREAM));
        assert!(
            !features_since("9.9.9").contains(PANE_STREAM),
            "hello reports it alone"
        );
    }

    #[test]
    fn a_server_from_before_hello_has_the_features_of_its_release() {
        assert!(features_since("0.3.83").is_empty());
        assert!(features_since("0.3.84").contains(PANE_DIRECTORY));
        assert!(features_since("0.4.0").contains(PANE_DIRECTORY));
        assert!(features_since("not a version").is_empty());
    }

    #[test]
    fn the_mismatch_message_names_the_side_to_update() {
        let (older, offer) = mismatch_message(PROTOCOL_VERSION - 1);
        assert!(older.contains("Update the pmux server") && offer, "{older}");
        let (newer, offer) = mismatch_message(PROTOCOL_VERSION + 1);
        assert!(newer.contains("Update Prismattyc") && !offer, "{newer}");
    }

    /// A server on a real local socket that answers each request line with
    /// the next of `replies`, and records what it was asked.
    fn fake_server(
        name: &str,
        replies: Vec<ControlResponse>,
    ) -> (std::path::PathBuf, std::thread::JoinHandle<Vec<String>>) {
        let socket =
            std::env::temp_dir().join(format!("pmux-compat-{name}-{}", std::process::id()));
        let _ = std::fs::remove_file(&socket);
        let listener = crate::local_socket::UnixListener::bind(&socket).unwrap();
        let thread = std::thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut writer = stream;
            let mut asked = Vec::new();
            for reply in replies {
                let mut line = String::new();
                if reader.read_line(&mut line).unwrap() == 0 {
                    break;
                }
                asked.push(line.trim_end().to_owned());
                let mut out = serde_json::to_vec(&reply).unwrap();
                out.push(b'\n');
                writer.write_all(&out).unwrap();
            }
            asked
        });
        (socket, thread)
    }

    #[test]
    fn an_older_server_of_this_generation_stays_usable_without_its_newer_features() {
        // What a 0.3.83 server sends: hello is an unknown request, answered
        // with id 0, and server_info names its release.
        let (socket, server) = fake_server(
            "older",
            vec![
                refused(
                    PROTOCOL_VERSION,
                    0,
                    ControlErrorCode::InvalidJson,
                    "unknown variant `hello`",
                ),
                ControlResponse {
                    version: PROTOCOL_VERSION,
                    request_id: 2,
                    body: ControlResponseBody::Ok {
                        response: ControlResponseData::ServerInfo {
                            package_version: "0.3.83".into(),
                            pid: 1,
                        },
                    },
                },
            ],
        );
        let compat = negotiate(&socket, Duration::from_secs(5)).unwrap();
        assert_eq!(
            compat,
            ServerCompat::Compatible {
                package_version: Some("0.3.83".into()),
                features: BTreeSet::new(),
            }
        );
        assert_eq!(
            compat
                .missing()
                .iter()
                .map(|feature| feature.name)
                .collect::<Vec<_>>(),
            [PANE_DIRECTORY]
        );
        let asked = server.join().unwrap();
        assert!(asked[0].contains(r#""type":"hello""#) && asked[0].contains(r#""version":1"#));
        assert!(asked[1].contains(r#""type":"server_info""#));
        let _ = std::fs::remove_file(&socket);
    }

    #[test]
    fn a_server_of_another_generation_is_a_mismatch() {
        let (socket, server) = fake_server(
            "newer",
            vec![refused(
                PROTOCOL_VERSION + 1,
                1,
                ControlErrorCode::IncompatibleVersion,
                "protocol 1 is incompatible with 2",
            )],
        );
        assert_eq!(
            negotiate(&socket, Duration::from_secs(5)).unwrap(),
            ServerCompat::Mismatch {
                server_generation: PROTOCOL_VERSION + 1
            }
        );
        assert_eq!(server.join().unwrap().len(), 1, "no second question");
        let _ = std::fs::remove_file(&socket);
    }
}
