// SPDX-License-Identifier: MIT
//! Inspect real component frames without terminal escape encoding.

use anyhow::{bail, Context, Result};
use pmux_plugin_api::host::pmux::view::frame;
use pmux_plugin_api::monitor::GraphStyle;
use prismattyc_mux::plugins::{decode_frame, Client, Reply, Request};

fn dimension(name: &str, default: u16) -> Result<u16> {
    match std::env::var(name) {
        Ok(value) => value.parse().with_context(|| format!("invalid {name}")),
        Err(std::env::VarError::NotPresent) => Ok(default),
        Err(error) => Err(error.into()),
    }
}

fn main() -> Result<()> {
    let mut arguments = std::env::args_os().skip(1);
    let socket = arguments
        .next()
        .context("usage: plugin_frame_probe SOCKET [braille|block|ascii]")?;
    let style = arguments
        .next()
        .map(|value| {
            value
                .into_string()
                .map_err(|_| anyhow::anyhow!("graph style must be UTF-8"))?
                .parse::<GraphStyle>()
                .map_err(anyhow::Error::msg)
        })
        .transpose()?
        .unwrap_or_default();
    anyhow::ensure!(
        arguments.next().is_none(),
        "unexpected frame probe arguments"
    );
    let mut client = Client::connect(std::path::Path::new(&socket))?;
    let viewport = frame::Viewport {
        columns: dimension("PCOLS", 100)?,
        rows: dimension("PROWS", 24)?,
        pixels: (std::env::var_os("PNOPIXELS").is_none()).then_some(frame::PixelSize {
            width: dimension("PPW", 8)?,
            height: dimension("PPH", 16)?,
        }),
    };
    let Reply::ViewOpened { handle } = client.request(Request::OpenView {
        endpoints: None,
        id: "org.moonbase.activity-monitor".into(),
        contribution: style.view().into(),
        viewport,
        preferences: frame::Preferences {
            motion: false,
            snapshot: true,
            ..Default::default()
        },
    })?
    else {
        bail!("expected view handle");
    };
    let mut last = None;
    for tick in 0..u64::from(dimension("PTICKS", 1)?) {
        let reply = client.request(Request::ViewEvent {
            handle: handle.clone(),
            event: frame::Event::Tick(frame::Clock {
                wall_ms: std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)?
                    .as_millis()
                    .try_into()?,
                monotonic_ms: tick * 40,
            }),
        })?;
        match reply {
            Reply::Frame {
                handle: returned,
                content,
                ..
            } => {
                anyhow::ensure!(returned == handle, "view handle mismatch");
                let decoded = decode_frame(&content, &viewport)?;
                eprintln!(
                    "tick {tick}: {} cells, {} tiles",
                    decoded.content().cells.len(),
                    decoded.content().tiles.len()
                );
                last = Some(decoded);
            }
            Reply::Idle | Reply::Retry { .. } => eprintln!("tick {tick}: waiting for a frame"),
            _ => bail!("unexpected view reply"),
        }
    }
    let content = last.context("view produced no frames")?;
    let title_in_pixels = content
        .content()
        .cells
        .chunks(usize::from(viewport.columns))
        .enumerate()
        .any(|(row, cells)| {
            let line = cells.iter().map(|c| c.text.as_str()).collect::<String>();
            line.find("Activity monitor").is_some_and(|offset| {
                let column = line[..offset].chars().count() as u16;
                content.content().tiles.iter().any(|tile| {
                    (tile.x..tile.x + tile.columns).contains(&column)
                        && (tile.y..tile.y + tile.rows).contains(&(row as u16))
                })
            })
        });
    let failure_pixels = content
        .content()
        .tiles
        .iter()
        .map(|tile| {
            tile.rgba
                .as_chunks::<4>()
                .0
                .iter()
                .filter(|pixel| **pixel == [255, 122, 107, 255])
                .count()
        })
        .sum::<usize>();
    let rasters = content.content().tiles.iter().map(|tile| serde_json::json!({"width":tile.pixel_width,"height":tile.pixel_height,"bytes":tile.rgba.len()})).collect::<Vec<_>>();
    println!(
        "{}",
        serde_json::json!({"title_in_pixels":title_in_pixels,"columns":viewport.columns,"rows":viewport.rows,"tiles":rasters.len(),"text":content.text(),"cells":content.content().cells.len(),"rasters":rasters,"failure_pixels":failure_pixels})
    );
    client.request(Request::CloseView { handle })?;
    Ok(())
}
