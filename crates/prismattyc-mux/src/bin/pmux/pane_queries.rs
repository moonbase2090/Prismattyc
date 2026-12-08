use super::*;
use prismattyc_mux::EventFilter;

const EVENTS: &str = "pmux events --json [--after SEQ] [--kind KIND]... [--session NAME|ID] [--pane ID] [--timeout MS]";
const PANES: &str = "pmux pane list --json [--session NAME|ID]\npmux pane inspect ID --json";

fn session_id(client: &mut Client, name: Option<String>) -> Result<Option<u64>> {
    name.map(|key| resolve_session(&take_snapshot(client)?, &key).map(|(id, _)| id))
        .transpose()
}

fn value(args: &mut impl Iterator<Item = String>, option: &str) -> Result<String> {
    args.next()
        .filter(|s| !s.starts_with("--"))
        .with_context(|| format!("{option} needs a value"))
}

fn help(args: &[String]) -> bool {
    args.iter().any(|s| matches!(s.as_str(), "--help" | "-h"))
}

pub(super) fn events(paths: &Paths, mut session: Option<String>, rest: Vec<String>) -> Result<()> {
    if help(&rest) {
        println!("{EVENTS}");
        return Ok(());
    }
    let (json, rest) = split_json_flag(rest);
    anyhow::ensure!(json, "{EVENTS}");
    let mut args = rest.into_iter();
    let mut after_sequence = None;
    let mut timeout_ms = 0;
    let mut filters = EventFilter::default();
    while let Some(opt) = args.next() {
        match opt.as_str() {
            "--after" => {
                after_sequence = Some(
                    value(&mut args, &opt)?
                        .parse()
                        .context("invalid sequence")?,
                )
            }
            "--kind" => {
                filters.kinds.insert(value(&mut args, &opt)?);
            }
            "--pane" => {
                filters.pane_id = Some(value(&mut args, &opt)?.parse().context("invalid pane ID")?)
            }
            "--session" if session.is_none() => session = Some(value(&mut args, &opt)?),
            "--timeout" => {
                timeout_ms = value(&mut args, &opt)?
                    .parse()
                    .context("invalid timeout in milliseconds")?
            }
            _ => bail!("unexpected argument {opt}\n{EVENTS}"),
        }
    }
    let mut client = Client::connect(&paths.socket)?;
    filters.session_id = session_id(&mut client, session)?;
    if timeout_ms == 0 {
        client.reader.get_ref().set_read_timeout(None)?;
    } else {
        client.hold_for_wait(timeout_ms)?;
    }
    let id = client.send_request(|request_id| ControlRequest::SubscribeEvents {
        version: PROTOCOL_VERSION,
        request_id,
        stream_version: 1,
        after_sequence,
        filters,
        timeout_ms,
    })?;
    loop {
        match client.read_matching(id)?.body {
            ControlResponseBody::Ok {
                response: ControlResponseData::EventStream { frames, done },
            } => {
                for frame in frames {
                    println!("{frame}");
                }
                if done {
                    return Ok(());
                }
            }
            ControlResponseBody::Error { error } => return Err(error.into()),
            _ => bail!("unexpected event stream response"),
        }
    }
}

pub(super) fn panes(paths: &Paths, mut session: Option<String>, rest: Vec<String>) -> Result<()> {
    if help(&rest) {
        println!("{PANES}");
        return Ok(());
    }
    let (json, rest) = split_json_flag(rest);
    anyhow::ensure!(json, "{PANES}");
    let mut args = rest.into_iter();
    match args.next().as_deref() {
        Some("inspect") => {
            let pane_id = value(&mut args, "inspect")?
                .parse()
                .context("invalid pane ID")?;
            anyhow::ensure!(session.is_none() && args.next().is_none(), "{PANES}");
            let mut client = Client::connect(&paths.socket)?;
            let ControlResponseData::PaneInspection { pane } =
                client.request(|request_id| ControlRequest::InspectPane {
                    version: PROTOCOL_VERSION,
                    request_id,
                    pane_id,
                })?
            else {
                bail!("unexpected pane inspection response");
            };
            println!("{}", serde_json::to_string(&pane)?);
        }
        Some("list") => {
            while let Some(opt) = args.next() {
                anyhow::ensure!(
                    opt == "--session" && session.is_none(),
                    "unexpected argument {opt}\n{PANES}"
                );
                session = Some(value(&mut args, &opt)?);
            }
            let mut client = Client::connect(&paths.socket)?;
            let session_id = session_id(&mut client, session)?;
            let ControlResponseData::PaneList { panes } =
                client.request(|request_id| ControlRequest::ListPanes {
                    version: PROTOCOL_VERSION,
                    request_id,
                    session_id,
                })?
            else {
                bail!("unexpected pane list response");
            };
            println!("{}", serde_json::to_string(&panes)?);
        }
        _ => bail!("{PANES}"),
    }
    Ok(())
}
