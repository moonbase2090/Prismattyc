// SPDX-License-Identifier: MIT
//! The previous protocol generation, as far as updating its server goes.
//!
//! A server only answers requests of its own generation, and a server from an
//! older release is already installed: nothing new can change what it
//! accepts. So this client keeps a frozen copy of the few requests the live
//! update sends to the running server, in the previous generation's shapes,
//! and reads only the parts of the replies it needs. These types never follow
//! changes to [`crate::control`]; when the generation is bumped, this module
//! moves to the generation being left behind (see the bump test in
//! `compat::tests`).

use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// The generation these shapes belong to: the one before
/// [`crate::PROTOCOL_VERSION`]. Before the first bump it is the current one,
/// so the path is exercised against today's server.
pub const GENERATION: u16 = 1;

// The dialect is the generation just left behind, or this one before the
// first bump. Bumping further without moving this module (and the previous
// generation's files under tests/fixtures) fails to build.
const _: () = assert!(
    GENERATION == crate::PROTOCOL_VERSION || GENERATION + 1 == crate::PROTOCOL_VERSION,
    "compat::previous must speak the generation before PROTOCOL_VERSION"
);

/// Requests of the previous generation, exactly as it parses them.
#[derive(Debug, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum Request {
    RegisterClient {
        version: u16,
        request_id: u64,
    },
    ServerInfo {
        version: u16,
        request_id: u64,
    },
    Snapshot {
        version: u16,
        request_id: u64,
    },
    HandoffUpgrade {
        version: u16,
        request_id: u64,
        client_id: u64,
        binary: PathBuf,
    },
    ShutdownServer {
        version: u16,
        request_id: u64,
        client_id: u64,
    },
    ShutdownIdle {
        version: u16,
        request_id: u64,
        client_id: u64,
    },
    DestroySession {
        version: u16,
        request_id: u64,
        session_id: u64,
    },
}

/// A session of a previous-generation server: what consent and the update's
/// report need, and nothing that may change shape.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Session {
    pub id: u64,
    pub name: String,
    #[serde(default)]
    pub space_id: Option<String>,
}

/// What `server_info` says.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServerInfo {
    pub package_version: String,
    pub pid: u32,
}

/// The server's refusal, as it worded it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Refused {
    pub request: &'static str,
    pub code: String,
    pub message: String,
}

impl std::fmt::Display for Refused {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "the pmux server refused {}: {}: {}",
            self.request, self.code, self.message
        )
    }
}

impl std::error::Error for Refused {}

/// One connection to a previous-generation server.
pub struct Connection {
    reader: BufReader<crate::local_socket::UnixStream>,
    writer: crate::local_socket::UnixStream,
    next_id: u64,
}

impl Connection {
    pub fn open(socket: &Path, timeout: Duration) -> Result<Self> {
        let stream = crate::local_socket::connect_timeout(socket, timeout)
            .with_context(|| format!("connect {}", socket.display()))?;
        stream.set_read_timeout(Some(timeout))?;
        stream.set_write_timeout(Some(timeout))?;
        Ok(Self {
            reader: BufReader::new(stream.try_clone()?),
            writer: stream,
            next_id: 1,
        })
    }

    /// Send one request and return the reply's `response` object, whose
    /// `kind` must be `kind`.
    fn ask(
        &mut self,
        name: &'static str,
        make: impl FnOnce(u64) -> Request,
        kind: &str,
    ) -> Result<Value> {
        let request_id = self.next_id;
        self.next_id += 1;
        let mut line = serde_json::to_vec(&make(request_id))?;
        line.push(b'\n');
        self.writer.write_all(&line)?;
        self.writer.flush()?;
        let reply = loop {
            let mut text = String::new();
            if self.reader.read_line(&mut text)? == 0 {
                bail!("the pmux server closed the connection");
            }
            let reply: Value =
                serde_json::from_str(&text).with_context(|| format!("read the reply to {name}"))?;
            let id = reply.get("request_id").and_then(Value::as_u64);
            // Earlier replies on this connection are skipped; a request the
            // server could not parse is answered with id 0.
            if id == Some(request_id) || id == Some(0) {
                break reply;
            }
        };
        match reply.get("status").and_then(Value::as_str) {
            Some("ok") => {
                let response = reply.get("response").cloned().unwrap_or(Value::Null);
                let got = response.get("kind").and_then(Value::as_str);
                if got != Some(kind) {
                    bail!("the pmux server answered {name} with {got:?}, not {kind}");
                }
                Ok(response)
            }
            Some("error") => {
                let error = reply.get("error");
                let text = |field: &str| {
                    error
                        .and_then(|error| error.get(field))
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_owned()
                };
                Err(Refused {
                    request: name,
                    code: text("code"),
                    message: text("message"),
                }
                .into())
            }
            other => bail!("the pmux server's reply to {name} has status {other:?}"),
        }
    }

    pub fn register_client(&mut self) -> Result<u64> {
        let response = self.ask(
            "register_client",
            |request_id| Request::RegisterClient {
                version: GENERATION,
                request_id,
            },
            "client_registered",
        )?;
        response
            .get("client_id")
            .and_then(Value::as_u64)
            .context("the pmux server registered no client id")
    }

    pub fn server_info(&mut self) -> Result<ServerInfo> {
        let response = self.ask(
            "server_info",
            |request_id| Request::ServerInfo {
                version: GENERATION,
                request_id,
            },
            "server_info",
        )?;
        Ok(ServerInfo {
            package_version: response
                .get("package_version")
                .and_then(Value::as_str)
                .context("the pmux server gave no version")?
                .to_owned(),
            pid: response
                .get("pid")
                .and_then(Value::as_u64)
                .and_then(|pid| u32::try_from(pid).ok())
                .context("the pmux server gave no process id")?,
        })
    }

    pub fn sessions(&mut self) -> Result<Vec<Session>> {
        let response = self.ask(
            "snapshot",
            |request_id| Request::Snapshot {
                version: GENERATION,
                request_id,
            },
            "snapshot",
        )?;
        let sessions = response
            .get("snapshot")
            .and_then(|snapshot| snapshot.get("sessions"))
            .cloned()
            .context("the pmux server's snapshot has no sessions")?;
        Ok(serde_json::from_value(sessions)?)
    }

    /// Ask the server to hand its sessions to `binary` and exit. `Ok` means it
    /// accepted; the handoff then happens in the server.
    pub fn handoff_upgrade(&mut self, client_id: u64, binary: &Path) -> Result<()> {
        self.ask(
            "handoff_upgrade",
            |request_id| Request::HandoffUpgrade {
                version: GENERATION,
                request_id,
                client_id,
                binary: binary.to_owned(),
            },
            "shutdown_accepted",
        )
        .map(drop)
    }

    /// Stop the server only if no session runs: the server checks and stops
    /// in one step, so a session started meanwhile keeps it running.
    pub fn shutdown_idle(&mut self, client_id: u64) -> Result<()> {
        self.ask(
            "shutdown_idle",
            |request_id| Request::ShutdownIdle {
                version: GENERATION,
                request_id,
                client_id,
            },
            "shutdown_accepted",
        )
        .map(drop)
    }

    /// End one session and its programs.
    pub fn destroy_session(&mut self, session_id: u64) -> Result<()> {
        self.ask(
            "destroy_session",
            |request_id| Request::DestroySession {
                version: GENERATION,
                request_id,
                session_id,
            },
            "mutation",
        )
        .map(drop)
    }

    pub fn shutdown_server(&mut self, client_id: u64) -> Result<()> {
        self.ask(
            "shutdown_server",
            |request_id| Request::ShutdownServer {
                version: GENERATION,
                request_id,
                client_id,
            },
            "shutdown_accepted",
        )
        .map(drop)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::control::ControlRequest;

    #[test]
    fn while_the_generations_match_every_frozen_request_parses_as_todays() {
        // After a bump the frozen shapes may differ from today's requests;
        // until then they must be exactly what today's server parses.
        if GENERATION != crate::PROTOCOL_VERSION {
            return;
        }
        let requests = [
            Request::RegisterClient {
                version: GENERATION,
                request_id: 1,
            },
            Request::ServerInfo {
                version: GENERATION,
                request_id: 2,
            },
            Request::Snapshot {
                version: GENERATION,
                request_id: 3,
            },
            Request::HandoffUpgrade {
                version: GENERATION,
                request_id: 4,
                client_id: 5,
                binary: PathBuf::from("pmuxd"),
            },
            Request::ShutdownServer {
                version: GENERATION,
                request_id: 6,
                client_id: 7,
            },
            Request::ShutdownIdle {
                version: GENERATION,
                request_id: 8,
                client_id: 9,
            },
            Request::DestroySession {
                version: GENERATION,
                request_id: 10,
                session_id: 11,
            },
        ];
        for request in requests {
            let line = serde_json::to_string(&request).unwrap();
            let parsed: ControlRequest =
                serde_json::from_str(&line).unwrap_or_else(|error| panic!("{line}: {error}"));
            assert_eq!(
                serde_json::to_value(&parsed).unwrap(),
                serde_json::to_value(&request).unwrap()
            );
        }
    }
}
