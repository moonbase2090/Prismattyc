//! Directory listings for the go-to-directory picker.
//!
//! The picker lists directories on the machine that owns the pane. A local
//! pane is listed in process; a remote pane is listed by `pmux dir list` on
//! its own machine, which reads one versioned JSON request on stdin and
//! writes one JSON reply. Both use [`answer`], so they behave the same.
//!
//! Only directories are listed, sorted by name. Listings are bounded in
//! entries and bytes, and every failure is a reply the picker can show, not a
//! broken pipe.

use std::io::Read;
use std::path::{Component, Path, PathBuf};

use serde::{Deserialize, Serialize};

/// The request and reply format this build reads and writes.
pub const DIR_LIST_VERSION: u32 = 1;
/// Most entries one reply carries; the rest are dropped and `truncated` set.
pub const MAX_ENTRIES: usize = 2000;
/// Largest request accepted on stdin.
pub const MAX_REQUEST_BYTES: u64 = 16 * 1024;
/// Largest reply a reader accepts. Entry names stop well before it.
pub const MAX_REPLY_BYTES: usize = 256 * 1024;
/// Reply bytes kept for everything around the entries, besides the path and
/// parent themselves.
const FRAME_BYTES: usize = 512;

/// What to list.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DirListRequest {
    pub version: u32,
    /// An absolute directory. Takes precedence over `pane`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<PathBuf>,
    /// A pane whose working directory is listed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pane: Option<u64>,
    /// Include hidden directories.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub hidden: bool,
}

/// One directory in a listing.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DirEntry {
    pub name: String,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub hidden: bool,
    /// A symbolic link (or Windows junction) to a directory.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub symlink: bool,
}

/// The directories inside `path`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DirListing {
    pub path: PathBuf,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent: Option<PathBuf>,
    pub entries: Vec<DirEntry>,
    /// More directories exist than the reply carries.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub truncated: bool,
    /// Directories left out because their names are not UTF-8.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub skipped: usize,
}

fn is_zero(value: &usize) -> bool {
    *value == 0
}

/// Why a listing could not be made.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DirListErrorKind {
    NotFound,
    PermissionDenied,
    NotADirectory,
    NotAbsolute,
    /// The pane has no known working directory.
    NoWorkingDirectory,
    /// The pane's shell reports a directory on another machine.
    ForeignHost,
    /// No pmux server answered for the pane.
    NoServer,
    /// A request or reply of another version.
    Unsupported,
    /// A request or reply that could not be read.
    Invalid,
    Other,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DirListError {
    pub kind: DirListErrorKind,
    pub message: String,
}

impl DirListError {
    pub fn new(kind: DirListErrorKind, message: impl Into<String>) -> Self {
        Self {
            kind,
            message: message.into(),
        }
    }

    fn io(path: &Path, error: &std::io::Error) -> Self {
        let kind = match error.kind() {
            std::io::ErrorKind::NotFound => DirListErrorKind::NotFound,
            std::io::ErrorKind::PermissionDenied => DirListErrorKind::PermissionDenied,
            std::io::ErrorKind::NotADirectory => DirListErrorKind::NotADirectory,
            _ => DirListErrorKind::Other,
        };
        Self::new(kind, format!("{}: {error}", path.display()))
    }
}

impl std::fmt::Display for DirListError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

/// One reply: a listing or an error, never both.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DirListReply {
    pub version: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub listing: Option<DirListing>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<DirListError>,
}

impl DirListReply {
    pub fn from_result(result: Result<DirListing, DirListError>) -> Self {
        let (listing, error) = match result {
            Ok(listing) => (Some(listing), None),
            Err(error) => (None, Some(error)),
        };
        Self {
            version: DIR_LIST_VERSION,
            listing,
            error,
        }
    }

    pub fn into_result(self) -> Result<DirListing, DirListError> {
        match (self.listing, self.error) {
            (Some(listing), None) => Ok(listing),
            (None, Some(error)) => Err(error),
            _ => Err(DirListError::new(
                DirListErrorKind::Invalid,
                "a directory reply must hold a listing or an error",
            )),
        }
    }
}

/// A pane's working directory as its pmux server knows it.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct PaneDirectory {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<PathBuf>,
    /// The host the shell named with the directory (`file://HOST/path`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host: Option<String>,
}

/// Read one request from `input`, refusing more than [`MAX_REQUEST_BYTES`].
pub fn read_request(input: impl Read) -> Result<DirListRequest, DirListError> {
    let mut bytes = Vec::new();
    input
        .take(MAX_REQUEST_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|error| DirListError::new(DirListErrorKind::Invalid, error.to_string()))?;
    if bytes.len() as u64 > MAX_REQUEST_BYTES {
        return Err(DirListError::new(
            DirListErrorKind::Invalid,
            "the directory request is too large",
        ));
    }
    let request: DirListRequest = serde_json::from_slice(&bytes).map_err(|error| {
        DirListError::new(
            DirListErrorKind::Invalid,
            format!("unreadable directory request: {error}"),
        )
    })?;
    if request.version != DIR_LIST_VERSION {
        return Err(DirListError::new(
            DirListErrorKind::Unsupported,
            format!(
                "directory request version {} is not {DIR_LIST_VERSION}",
                request.version
            ),
        ));
    }
    Ok(request)
}

/// Read a reply, refusing more than [`MAX_REPLY_BYTES`] or another version.
pub fn parse_reply(bytes: &[u8]) -> Result<DirListing, DirListError> {
    if bytes.len() > MAX_REPLY_BYTES {
        return Err(DirListError::new(
            DirListErrorKind::Invalid,
            "the directory reply is too large",
        ));
    }
    let reply: DirListReply = serde_json::from_slice(bytes).map_err(|error| {
        DirListError::new(
            DirListErrorKind::Invalid,
            format!("unreadable directory reply: {error}"),
        )
    })?;
    if reply.version != DIR_LIST_VERSION {
        return Err(DirListError::new(
            DirListErrorKind::Unsupported,
            format!(
                "directory reply version {} is not {DIR_LIST_VERSION}; update pmux on that machine",
                reply.version
            ),
        ));
    }
    reply.into_result()
}

/// Answer `request`. `pane_directory` looks up a pane's working directory
/// and is only called when the request names a pane and no path.
pub fn answer(
    request: &DirListRequest,
    pane_directory: impl FnOnce(u64) -> Result<PaneDirectory, DirListError>,
) -> DirListReply {
    DirListReply::from_result(
        resolve(request, pane_directory).and_then(|path| list_dir(&path, request.hidden)),
    )
}

fn resolve(
    request: &DirListRequest,
    pane_directory: impl FnOnce(u64) -> Result<PaneDirectory, DirListError>,
) -> Result<PathBuf, DirListError> {
    if let Some(path) = &request.path {
        return Ok(path.clone());
    }
    let Some(pane) = request.pane else {
        return Err(DirListError::new(
            DirListErrorKind::Invalid,
            "a directory request names a path or a pane",
        ));
    };
    let directory = pane_directory(pane)?;
    if let Some(host) = directory.host.as_deref().filter(|host| !is_this_host(host)) {
        return Err(DirListError::new(
            DirListErrorKind::ForeignHost,
            format!("pane {pane} is in a shell on {host}; its folders cannot be listed here"),
        ));
    }
    directory.path.ok_or_else(|| {
        DirListError::new(
            DirListErrorKind::NoWorkingDirectory,
            format!("pane {pane} has no known working directory"),
        )
    })
}

/// List the directories inside `path`, an absolute path. `.` and `..` in it
/// are resolved by name, without following links.
pub fn list_dir(path: &Path, hidden: bool) -> Result<DirListing, DirListError> {
    if !path.is_absolute() {
        return Err(DirListError::new(
            DirListErrorKind::NotAbsolute,
            format!("{} is not an absolute path", path.display()),
        ));
    }
    let path = normalize(path);
    let metadata = std::fs::metadata(&path).map_err(|error| DirListError::io(&path, &error))?;
    if !metadata.is_dir() {
        return Err(DirListError::new(
            DirListErrorKind::NotADirectory,
            format!("{} is not a directory", path.display()),
        ));
    }
    let reader = std::fs::read_dir(&path).map_err(|error| DirListError::io(&path, &error))?;
    let mut entries = Vec::new();
    let mut skipped = 0;
    for entry in reader.flatten() {
        let Ok(file_type) = entry.file_type() else {
            continue;
        };
        let symlink = file_type.is_symlink();
        let is_dir = if symlink {
            // A link counts when it leads to a directory; a broken one does not.
            std::fs::metadata(entry.path()).is_ok_and(|target| target.is_dir())
        } else {
            file_type.is_dir()
        };
        if !is_dir {
            continue;
        }
        let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
            skipped += 1;
            continue;
        };
        let hidden_entry = is_hidden(&name, &entry);
        if hidden_entry && !hidden {
            continue;
        }
        entries.push(DirEntry {
            name,
            hidden: hidden_entry,
            symlink,
        });
    }
    entries.sort_by(|a, b| {
        a.name
            .to_lowercase()
            .cmp(&b.name.to_lowercase())
            .then_with(|| a.name.cmp(&b.name))
    });
    // Budget by the size each entry takes in the JSON reply: escaping can
    // double a name. The path appears twice, as `path` and as part of
    // `parent`.
    let path_bytes = serde_json::to_vec(&path).map_or(MAX_REPLY_BYTES, |json| json.len());
    let mut budget = MAX_REPLY_BYTES.saturating_sub(FRAME_BYTES + 2 * path_bytes);
    let mut truncated = false;
    let mut kept = 0;
    for entry in &entries {
        // The entry and the comma before the next one.
        let size = serde_json::to_vec(entry).map_or(usize::MAX, |json| json.len() + 1);
        if kept == MAX_ENTRIES || size > budget {
            truncated = true;
            break;
        }
        budget -= size;
        kept += 1;
    }
    entries.truncate(kept);
    Ok(DirListing {
        parent: path.parent().map(Path::to_path_buf),
        path,
        entries,
        truncated,
        skipped,
    })
}

/// Resolve `.` and `..` by name. `..` at the root stays at the root.
fn normalize(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                let at_root = out.parent().is_none();
                if !at_root {
                    out.pop();
                }
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

#[cfg(windows)]
fn is_hidden(name: &str, entry: &std::fs::DirEntry) -> bool {
    use std::os::windows::fs::MetadataExt;
    const FILE_ATTRIBUTE_HIDDEN: u32 = 0x2;
    name.starts_with('.')
        || entry
            .metadata()
            .is_ok_and(|metadata| metadata.file_attributes() & FILE_ATTRIBUTE_HIDDEN != 0)
}

#[cfg(not(windows))]
fn is_hidden(name: &str, _entry: &std::fs::DirEntry) -> bool {
    name.starts_with('.')
}

/// Whether a host named in an OSC 7 report is this machine.
pub fn is_this_host(host: &str) -> bool {
    host_matches(host, &crate::platform::host_name())
}

/// Two full names (with a domain) must be equal. Only when either side is a
/// bare short name do the first labels decide, so a same-named machine in
/// another domain never counts as this one.
fn host_matches(host: &str, this: &Option<String>) -> bool {
    let normalize = |name: &str| name.trim().trim_end_matches('.').to_ascii_lowercase();
    let host = normalize(host);
    if host.is_empty() || host == "localhost" || host == "127.0.0.1" || host == "::1" {
        return true;
    }
    let Some(this) = this.as_deref().map(normalize) else {
        return false;
    };
    if host == this {
        return true;
    }
    let first = |name: &str| name.split('.').next().unwrap_or_default().to_string();
    match (host.contains('.'), this.contains('.')) {
        (true, true) => false,
        _ => first(&host) == first(&this),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Scratch(PathBuf);

    impl Scratch {
        fn new(name: &str) -> Self {
            let dir = std::env::temp_dir().join(format!("dir-list-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }
        fn dir(&self, name: &str) -> PathBuf {
            let path = self.0.join(name);
            std::fs::create_dir_all(&path).unwrap();
            path
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn names(listing: &DirListing) -> Vec<&str> {
        listing
            .entries
            .iter()
            .map(|entry| entry.name.as_str())
            .collect()
    }

    #[test]
    fn only_directories_are_listed_sorted_by_name() {
        let scratch = Scratch::new("sorted");
        for name in ["beta", "Alpha", "gamma"] {
            scratch.dir(name);
        }
        std::fs::write(scratch.0.join("notes.txt"), b"x").unwrap();
        let listing = list_dir(&scratch.0, false).unwrap();
        assert_eq!(names(&listing), ["Alpha", "beta", "gamma"]);
        assert_eq!(listing.path, scratch.0);
        assert_eq!(listing.parent.as_deref(), scratch.0.parent());
        assert!(!listing.truncated);
    }

    #[test]
    fn hidden_directories_appear_only_when_asked_for() {
        let scratch = Scratch::new("hidden");
        scratch.dir(".git");
        scratch.dir("src");
        assert_eq!(names(&list_dir(&scratch.0, false).unwrap()), ["src"]);
        let all = list_dir(&scratch.0, true).unwrap();
        assert_eq!(names(&all), [".git", "src"]);
        assert!(all.entries[0].hidden);
        assert!(!all.entries[1].hidden);
    }

    #[cfg(unix)]
    #[test]
    fn a_link_to_a_directory_is_listed_and_marked_and_a_broken_one_is_not() {
        let scratch = Scratch::new("links");
        let target = scratch.dir("real");
        std::os::unix::fs::symlink(&target, scratch.0.join("shortcut")).unwrap();
        std::os::unix::fs::symlink(scratch.0.join("gone"), scratch.0.join("broken")).unwrap();
        std::os::unix::fs::symlink(scratch.0.join("file"), scratch.0.join("to-file")).unwrap();
        std::fs::write(scratch.0.join("file"), b"x").unwrap();
        let listing = list_dir(&scratch.0, false).unwrap();
        assert_eq!(names(&listing), ["real", "shortcut"]);
        assert!(!listing.entries[0].symlink);
        assert!(listing.entries[1].symlink);
    }

    #[cfg(windows)]
    #[test]
    fn a_directory_with_the_hidden_attribute_is_hidden_on_windows() {
        use std::os::windows::ffi::OsStrExt;
        use windows_sys::Win32::Storage::FileSystem::{SetFileAttributesW, FILE_ATTRIBUTE_HIDDEN};
        let scratch = Scratch::new("win-hidden");
        let appdata = scratch.dir("AppData");
        scratch.dir("Projects");
        let wide: Vec<u16> = appdata.as_os_str().encode_wide().chain(Some(0)).collect();
        // SAFETY: `wide` is a NUL-terminated path that outlives the call.
        assert_ne!(
            unsafe { SetFileAttributesW(wide.as_ptr(), FILE_ATTRIBUTE_HIDDEN) },
            0
        );
        assert_eq!(names(&list_dir(&scratch.0, false).unwrap()), ["Projects"]);
        let all = list_dir(&scratch.0, true).unwrap();
        assert_eq!(names(&all), ["AppData", "Projects"]);
        assert!(all.entries[0].hidden);
    }

    #[test]
    fn a_large_directory_is_cut_at_the_entry_limit() {
        let scratch = Scratch::new("large");
        for index in 0..MAX_ENTRIES + 5 {
            scratch.dir(&format!("d{index:05}"));
        }
        let listing = list_dir(&scratch.0, false).unwrap();
        assert_eq!(listing.entries.len(), MAX_ENTRIES);
        assert!(listing.truncated);
        assert_eq!(listing.entries[0].name, "d00000");
        let reply = serde_json::to_vec(&DirListReply::from_result(Ok(listing))).unwrap();
        assert!(reply.len() <= MAX_REPLY_BYTES, "{} bytes", reply.len());
        assert_eq!(parse_reply(&reply).unwrap().entries.len(), MAX_ENTRIES);
    }

    #[cfg(unix)]
    #[test]
    fn names_that_grow_when_escaped_still_fit_the_reply_limit() {
        // Every backslash doubles in JSON, so raw name bytes undercount the
        // reply.
        let scratch = Scratch::new("escaped");
        for index in 0..700 {
            scratch.dir(&format!("{index:04}{}", "\\".repeat(240)));
        }
        let listing = list_dir(&scratch.0, false).unwrap();
        let reply = serde_json::to_vec(&DirListReply::from_result(Ok(listing.clone()))).unwrap();
        assert!(reply.len() <= MAX_REPLY_BYTES, "{} bytes", reply.len());
        assert!(listing.truncated, "dropped entries must be marked");
        assert!(listing.entries.len() < 700);
        assert_eq!(
            parse_reply(&reply).unwrap().entries.len(),
            listing.entries.len()
        );
    }

    #[test]
    fn dot_and_dot_dot_resolve_by_name() {
        let scratch = Scratch::new("normalize");
        let inner = scratch.dir("a/b");
        let listing = list_dir(&inner.join("..").join(".").join("b").join(".."), false).unwrap();
        assert_eq!(listing.path, scratch.0.join("a"));
        assert_eq!(names(&listing), ["b"]);
        assert_eq!(normalize(Path::new("/..")), PathBuf::from("/"));
    }

    #[test]
    fn listing_failures_say_why() {
        let scratch = Scratch::new("errors");
        let file = scratch.0.join("file");
        std::fs::write(&file, b"x").unwrap();
        let kind = |path: &Path| list_dir(path, false).unwrap_err().kind;
        assert_eq!(kind(&scratch.0.join("missing")), DirListErrorKind::NotFound);
        assert_eq!(kind(&file), DirListErrorKind::NotADirectory);
        assert_eq!(
            kind(Path::new("relative/dir")),
            DirListErrorKind::NotAbsolute
        );
    }

    #[cfg(unix)]
    #[test]
    fn an_unreadable_directory_is_permission_denied() {
        use std::os::unix::fs::PermissionsExt;
        let scratch = Scratch::new("denied");
        let locked = scratch.dir("locked");
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o000)).unwrap();
        let result = list_dir(&locked, false);
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o755)).unwrap();
        // Root reads any directory; the check only means something for a user.
        if unsafe { libc::geteuid() } != 0 {
            assert_eq!(result.unwrap_err().kind, DirListErrorKind::PermissionDenied);
        }
    }

    #[test]
    fn a_request_names_a_path_or_a_pane() {
        let scratch = Scratch::new("request");
        scratch.dir("src");
        let by_path = DirListRequest {
            version: DIR_LIST_VERSION,
            path: Some(scratch.0.clone()),
            pane: Some(7),
            hidden: false,
        };
        let reply = answer(&by_path, |_| {
            panic!("a path request never looks up the pane")
        });
        assert_eq!(names(&reply.into_result().unwrap()), ["src"]);

        let by_pane = DirListRequest {
            path: None,
            ..by_path.clone()
        };
        let reply = answer(&by_pane, |pane| {
            assert_eq!(pane, 7);
            Ok(PaneDirectory {
                path: Some(scratch.0.clone()),
                host: None,
            })
        });
        assert_eq!(reply.into_result().unwrap().path, scratch.0);

        let no_cwd = answer(&by_pane, |_| Ok(PaneDirectory::default()));
        assert_eq!(
            no_cwd.into_result().unwrap_err().kind,
            DirListErrorKind::NoWorkingDirectory
        );
        let neither = DirListRequest {
            pane: None,
            ..by_pane
        };
        assert_eq!(
            answer(&neither, |_| unreachable!())
                .into_result()
                .unwrap_err()
                .kind,
            DirListErrorKind::Invalid
        );
    }

    #[test]
    fn a_pane_whose_shell_is_on_another_machine_is_not_listed_here() {
        let request = DirListRequest {
            version: DIR_LIST_VERSION,
            path: None,
            pane: Some(3),
            hidden: false,
        };
        let reply = answer(&request, |_| {
            Ok(PaneDirectory {
                path: Some(std::env::temp_dir()),
                host: Some("some-other-machine.example".into()),
            })
        });
        let error = reply.into_result().unwrap_err();
        assert_eq!(error.kind, DirListErrorKind::ForeignHost);
        assert!(error.message.contains("some-other-machine.example"));
    }

    #[test]
    fn hosts_that_name_this_machine_are_local() {
        let this = Some("Dev-Box.example.net".to_string());
        assert!(host_matches("", &this));
        assert!(host_matches("localhost", &this));
        assert!(host_matches("dev-box", &this));
        assert!(host_matches("DEV-BOX.example.net", &this));
        assert!(
            host_matches("dev-box.example.net.", &this),
            "a trailing root dot"
        );
        assert!(!host_matches("build-box", &this));
        assert!(!host_matches("build-box", &None));
        // A full name in another domain is another machine, even with the
        // same first label.
        assert!(!host_matches("dev-box.other.net", &this));
        assert!(!host_matches("dev-box.local", &this));
        // When this machine knows only its short name, a full name with
        // that first label is accepted.
        let short = Some("dev-box".to_string());
        assert!(host_matches("dev-box.example.net", &short));
        assert!(!host_matches("other-box.example.net", &short));
    }

    #[test]
    fn requests_and_replies_are_checked_before_use() {
        let read = |text: &str| read_request(text.as_bytes()).map_err(|error| error.kind);
        assert_eq!(
            read(r#"{"version":1,"path":"/tmp","hidden":true}"#).unwrap(),
            DirListRequest {
                version: 1,
                path: Some(PathBuf::from("/tmp")),
                pane: None,
                hidden: true,
            }
        );
        assert_eq!(
            read(r#"{"version":2,"path":"/tmp"}"#),
            Err(DirListErrorKind::Unsupported)
        );
        assert_eq!(
            read(r#"{"version":1,"path":"/tmp","shell":"rm -rf"}"#),
            Err(DirListErrorKind::Invalid)
        );
        assert_eq!(read("not json"), Err(DirListErrorKind::Invalid));
        let huge = format!(
            r#"{{"version":1,"path":"/{}"}}"#,
            "a".repeat(MAX_REQUEST_BYTES as usize)
        );
        assert_eq!(read(&huge), Err(DirListErrorKind::Invalid));

        assert_eq!(
            parse_reply(br#"{"version":2,"listing":{"path":"/","entries":[]}}"#)
                .unwrap_err()
                .kind,
            DirListErrorKind::Unsupported
        );
        assert_eq!(
            parse_reply(br#"{"version":1}"#).unwrap_err().kind,
            DirListErrorKind::Invalid
        );
        assert_eq!(
            parse_reply(&vec![b' '; MAX_REPLY_BYTES + 1])
                .unwrap_err()
                .kind,
            DirListErrorKind::Invalid
        );
        let error =
            parse_reply(br#"{"version":1,"error":{"kind":"permission_denied","message":"no"}}"#)
                .unwrap_err();
        assert_eq!(error.kind, DirListErrorKind::PermissionDenied);
    }
}
