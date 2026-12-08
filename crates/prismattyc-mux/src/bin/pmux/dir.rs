// SPDX-License-Identifier: MIT
//! `pmux dir list`: the directories in a folder, or in a pane's working
//! directory, as one JSON reply. The go-to-directory picker runs it over SSH
//! for remote panes, so it takes its request as data, never as shell text.
use super::*;
use prismattyc_mux::dir_list::{
    self, DirListError, DirListErrorKind, DirListReply, DirListRequest, PaneDirectory,
    DIR_LIST_VERSION,
};
use std::io::Write;

const HELP: &str = "pmux dir list [--path DIR | --pane ID] [--hidden]

Print the directories in DIR, or in a pane's working directory, as one JSON
reply. Only directories are listed, sorted by name, up to 2000 of them.
With no --path or --pane, read one JSON request from stdin, for example
  {\"version\":1,\"path\":\"/srv/work/src\"}
  {\"version\":1,\"pane\":3,\"hidden\":true}
A failure is a reply with an error kind and message; the exit status is 0
whenever a reply was written.";

pub(super) fn run(paths: &Paths, args: Vec<String>) -> Result<()> {
    if args.iter().any(|arg| arg == "--help" || arg == "-h") {
        println!("{HELP}");
        return Ok(());
    }
    let mut args = args.into_iter();
    ensure!(
        args.next().as_deref() == Some("list"),
        "use pmux dir list (see pmux dir --help)"
    );
    let flags: Vec<String> = args.collect();
    let request = if flags.is_empty() {
        dir_list::read_request(std::io::stdin().lock())
    } else {
        Ok(parse_flags(&flags)?)
    };
    let reply = match request {
        Ok(request) => dir_list::answer(&request, |pane| pane_directory(paths, pane)),
        Err(error) => DirListReply::from_result(Err(error)),
    };
    let mut out = std::io::stdout().lock();
    let written = serde_json::to_writer(&mut out, &reply)
        .map_err(std::io::Error::from)
        .and_then(|()| writeln!(out))
        .and_then(|()| out.flush());
    prismattyc_mux::cli_output::checked(written)?;
    Ok(())
}

fn parse_flags(args: &[String]) -> Result<DirListRequest> {
    let mut request = DirListRequest {
        version: DIR_LIST_VERSION,
        path: None,
        pane: None,
        hidden: false,
    };
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--path" => {
                request.path = Some(PathBuf::from(
                    args.next().context("--path needs a directory")?,
                ));
            }
            "--pane" => {
                let value = args.next().context("--pane needs a pane id")?;
                request.pane = Some(value.parse().context("--pane is not a pane id")?);
            }
            "--hidden" => request.hidden = true,
            other => bail!("unknown option {other} (see pmux dir --help)"),
        }
    }
    ensure!(
        request.path.is_some() || request.pane.is_some(),
        "give --path DIR or --pane ID"
    );
    Ok(request)
}

/// Ask the running pmux server for a pane's working directory. Never starts
/// a server.
fn pane_directory(paths: &Paths, pane: u64) -> Result<PaneDirectory, DirListError> {
    let mut client = Client::connect(&paths.socket).map_err(|error| {
        DirListError::new(
            DirListErrorKind::NoServer,
            format!("no pmux server is running here: {error:#}"),
        )
    })?;
    match client.request(|request_id| ControlRequest::PaneDirectory {
        version: PROTOCOL_VERSION,
        request_id,
        pane_id: pane,
    }) {
        Ok(ControlResponseData::PaneDirectory { directory }) => Ok(directory),
        Ok(other) => Err(DirListError::new(
            DirListErrorKind::Other,
            format!("unexpected answer from the pmux server: {other:?}"),
        )),
        // An older server does not know the request and never answers it.
        Err(error) if error.chain().any(|cause| cause.is::<std::io::Error>()) => {
            Err(DirListError::new(
                DirListErrorKind::Unsupported,
                format!(
                    "the pmux server did not answer about pane {pane}; it may be older than \
                     this pmux, so restart it to update ({error:#})"
                ),
            ))
        }
        Err(error) => Err(DirListError::new(
            DirListErrorKind::NotFound,
            format!("pane {pane}: {error:#}"),
        )),
    }
}
