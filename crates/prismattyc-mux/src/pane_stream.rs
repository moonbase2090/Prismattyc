// SPDX-License-Identifier: MIT
//! The binary pane stream for page clients.
//!
//! A client opens a stream with one `open_pane_stream` JSON line on the
//! control socket and gets one `pane_stream_opened` JSON line back. After
//! that the connection carries only frames, both ways: a `u8` kind, a `u32`
//! little-endian payload length, then the payload, at most
//! [`MAX_PAYLOAD`] bytes. Sequence numbers are pane-log event sequences, so
//! output, size changes and exit arrive in the order they happened, and a
//! client resumes from the last event it applied.

use std::io::{self, Read, Write};

/// The largest payload one frame carries.
pub const MAX_PAYLOAD: usize = 64 * 1024;
/// Bytes before a frame's payload: its kind and length.
pub const HEADER: usize = 5;

/// A frame from pmuxd to the client.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ServerFrame {
    /// PTY output: the pane-log event `seq` it was recorded as, and its bytes.
    Output { seq: u64, bytes: Vec<u8> },
    /// One piece of the pane's emulator state, `EmulatorStateV1` as JSON.
    /// The client applies events after `through_seq` once it has all
    /// `total` bytes; the last piece ends at `offset + data.len() == total`.
    Snapshot {
        through_seq: u64,
        total: u64,
        offset: u64,
        data: Vec<u8>,
    },
    /// Who holds the pane's input lease; 0 when no one does.
    Lease { holder: u64 },
    /// The pane's size changed, at pane-log event `seq`.
    Size { seq: u64, cols: u16, rows: u16 },
    /// The pane's program exited; the stream ends after this frame.
    Exit { status: i32 },
    /// The answer to a [`ClientFrame::Ping`].
    Pong { token: u64 },
}

/// A frame from the client to pmuxd.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ClientFrame {
    /// Bytes for the pane's program.
    Input { bytes: Vec<u8> },
    /// The client's size for the pane, in cells and cell pixels.
    Resize {
        cols: u16,
        rows: u16,
        cell_px_w: u16,
        cell_px_h: u16,
    },
    /// The client has applied every event through `seq`.
    Ack { seq: u64 },
    /// A latency check; answered with [`ServerFrame::Pong`].
    Ping { token: u64 },
}

const OUTPUT: u8 = 0x01;
const SNAPSHOT: u8 = 0x02;
const LEASE: u8 = 0x03;
const SIZE: u8 = 0x04;
const EXIT: u8 = 0x05;
const PONG: u8 = 0x06;
const INPUT: u8 = 0x81;
const RESIZE: u8 = 0x82;
const ACK: u8 = 0x83;
const PING: u8 = 0x84;

/// The fixed bytes before an output frame's PTY bytes.
pub const OUTPUT_PREFIX: usize = 8;
/// The fixed bytes before a snapshot frame's data.
pub const SNAPSHOT_PREFIX: usize = 24;

fn frame(kind: u8, payload: &[u8], out: &mut Vec<u8>) -> io::Result<()> {
    if payload.len() > MAX_PAYLOAD {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!(
                "pane stream payload of {} bytes exceeds {MAX_PAYLOAD}",
                payload.len()
            ),
        ));
    }
    out.push(kind);
    out.extend_from_slice(&(payload.len() as u32).to_le_bytes());
    out.extend_from_slice(payload);
    Ok(())
}

impl ServerFrame {
    /// Append this frame's bytes to `out`.
    pub fn encode(&self, out: &mut Vec<u8>) -> io::Result<()> {
        let mut payload = Vec::new();
        let kind = match self {
            Self::Output { seq, bytes } => {
                payload.extend_from_slice(&seq.to_le_bytes());
                payload.extend_from_slice(bytes);
                OUTPUT
            }
            Self::Snapshot {
                through_seq,
                total,
                offset,
                data,
            } => {
                payload.extend_from_slice(&through_seq.to_le_bytes());
                payload.extend_from_slice(&total.to_le_bytes());
                payload.extend_from_slice(&offset.to_le_bytes());
                payload.extend_from_slice(data);
                SNAPSHOT
            }
            Self::Lease { holder } => {
                payload.extend_from_slice(&holder.to_le_bytes());
                LEASE
            }
            Self::Size { seq, cols, rows } => {
                payload.extend_from_slice(&seq.to_le_bytes());
                payload.extend_from_slice(&cols.to_le_bytes());
                payload.extend_from_slice(&rows.to_le_bytes());
                SIZE
            }
            Self::Exit { status } => {
                payload.extend_from_slice(&status.to_le_bytes());
                EXIT
            }
            Self::Pong { token } => {
                payload.extend_from_slice(&token.to_le_bytes());
                PONG
            }
        };
        frame(kind, &payload, out)
    }

    /// Read one frame, or `None` at a clean end of stream.
    pub fn read(input: &mut impl Read) -> io::Result<Option<Self>> {
        let Some((kind, payload)) = read_frame(input)? else {
            return Ok(None);
        };
        let mut at = Cursor::new(&payload);
        let frame = match kind {
            OUTPUT => Self::Output {
                seq: at.u64()?,
                bytes: at.rest(),
            },
            SNAPSHOT => Self::Snapshot {
                through_seq: at.u64()?,
                total: at.u64()?,
                offset: at.u64()?,
                data: at.rest(),
            },
            LEASE => Self::Lease { holder: at.u64()? },
            SIZE => Self::Size {
                seq: at.u64()?,
                cols: at.u16()?,
                rows: at.u16()?,
            },
            EXIT => Self::Exit { status: at.i32()? },
            PONG => Self::Pong { token: at.u64()? },
            other => return Err(unknown(other)),
        };
        Ok(Some(frame))
    }
}

impl ClientFrame {
    /// Append this frame's bytes to `out`.
    pub fn encode(&self, out: &mut Vec<u8>) -> io::Result<()> {
        let mut payload = Vec::new();
        let kind = match self {
            Self::Input { bytes } => {
                payload.extend_from_slice(bytes);
                INPUT
            }
            Self::Resize {
                cols,
                rows,
                cell_px_w,
                cell_px_h,
            } => {
                for value in [cols, rows, cell_px_w, cell_px_h] {
                    payload.extend_from_slice(&value.to_le_bytes());
                }
                RESIZE
            }
            Self::Ack { seq } => {
                payload.extend_from_slice(&seq.to_le_bytes());
                ACK
            }
            Self::Ping { token } => {
                payload.extend_from_slice(&token.to_le_bytes());
                PING
            }
        };
        frame(kind, &payload, out)
    }

    /// Read one frame, or `None` at a clean end of stream.
    pub fn read(input: &mut impl Read) -> io::Result<Option<Self>> {
        let Some((kind, payload)) = read_frame(input)? else {
            return Ok(None);
        };
        let mut at = Cursor::new(&payload);
        let frame = match kind {
            INPUT => Self::Input { bytes: at.rest() },
            RESIZE => Self::Resize {
                cols: at.u16()?,
                rows: at.u16()?,
                cell_px_w: at.u16()?,
                cell_px_h: at.u16()?,
            },
            ACK => Self::Ack { seq: at.u64()? },
            PING => Self::Ping { token: at.u64()? },
            other => return Err(unknown(other)),
        };
        Ok(Some(frame))
    }
}

/// Split PTY output recorded as event `seq` into frames that fit
/// [`MAX_PAYLOAD`]. Every piece carries the same `seq`; the client counts
/// the event applied once it has the last.
pub fn output_frames(seq: u64, bytes: &[u8]) -> Vec<ServerFrame> {
    let room = MAX_PAYLOAD - OUTPUT_PREFIX;
    if bytes.is_empty() {
        return vec![ServerFrame::Output {
            seq,
            bytes: Vec::new(),
        }];
    }
    bytes
        .chunks(room)
        .map(|chunk| ServerFrame::Output {
            seq,
            bytes: chunk.to_vec(),
        })
        .collect()
}

/// Split an emulator state into snapshot frames that fit [`MAX_PAYLOAD`].
pub fn snapshot_frames(through_seq: u64, state: &[u8]) -> Vec<ServerFrame> {
    let room = MAX_PAYLOAD - SNAPSHOT_PREFIX;
    let total = state.len() as u64;
    if state.is_empty() {
        return vec![ServerFrame::Snapshot {
            through_seq,
            total,
            offset: 0,
            data: Vec::new(),
        }];
    }
    state
        .chunks(room)
        .enumerate()
        .map(|(index, chunk)| ServerFrame::Snapshot {
            through_seq,
            total,
            offset: (index * room) as u64,
            data: chunk.to_vec(),
        })
        .collect()
}

/// Write `frames` to `out` as one buffer, so a burst costs one write.
pub fn write_frames(out: &mut impl Write, frames: &[ServerFrame]) -> io::Result<()> {
    let mut bytes = Vec::with_capacity(frames.len() * (HEADER + 16));
    for frame in frames {
        frame.encode(&mut bytes)?;
    }
    out.write_all(&bytes)?;
    out.flush()
}

/// Take the next whole client frame from the front of `buffer`, leaving any
/// partial frame for the next read. A socket read that times out mid-frame
/// loses nothing.
pub fn take_client_frame(buffer: &mut Vec<u8>) -> io::Result<Option<ClientFrame>> {
    if buffer.len() < HEADER {
        return Ok(None);
    }
    let length = u32::from_le_bytes([buffer[1], buffer[2], buffer[3], buffer[4]]) as usize;
    if length > MAX_PAYLOAD {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("pane stream frame of {length} bytes exceeds {MAX_PAYLOAD}"),
        ));
    }
    if buffer.len() < HEADER + length {
        return Ok(None);
    }
    let frame: Vec<u8> = buffer.drain(..HEADER + length).collect();
    ClientFrame::read(&mut frame.as_slice())
}

fn read_frame(input: &mut impl Read) -> io::Result<Option<(u8, Vec<u8>)>> {
    let mut header = [0u8; HEADER];
    let mut got = 0;
    while got < HEADER {
        match input.read(&mut header[got..]) {
            Ok(0) if got == 0 => return Ok(None),
            Ok(0) => return Err(io::ErrorKind::UnexpectedEof.into()),
            Ok(n) => got += n,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(error) => return Err(error),
        }
    }
    let length = u32::from_le_bytes([header[1], header[2], header[3], header[4]]) as usize;
    if length > MAX_PAYLOAD {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("pane stream frame of {length} bytes exceeds {MAX_PAYLOAD}"),
        ));
    }
    let mut payload = vec![0u8; length];
    input.read_exact(&mut payload)?;
    Ok(Some((header[0], payload)))
}

fn unknown(kind: u8) -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        format!("unknown pane stream frame kind {kind:#04x}"),
    )
}

struct Cursor<'a> {
    bytes: &'a [u8],
    at: usize,
}

impl<'a> Cursor<'a> {
    fn new(bytes: &'a [u8]) -> Self {
        Self { bytes, at: 0 }
    }

    fn take<const N: usize>(&mut self) -> io::Result<[u8; N]> {
        let end = self.at + N;
        let slice = self.bytes.get(self.at..end).ok_or_else(|| {
            io::Error::new(io::ErrorKind::InvalidData, "pane stream frame is too short")
        })?;
        self.at = end;
        Ok(slice.try_into().expect("N bytes"))
    }

    fn u16(&mut self) -> io::Result<u16> {
        Ok(u16::from_le_bytes(self.take()?))
    }

    fn u64(&mut self) -> io::Result<u64> {
        Ok(u64::from_le_bytes(self.take()?))
    }

    fn i32(&mut self) -> io::Result<i32> {
        Ok(i32::from_le_bytes(self.take()?))
    }

    fn rest(&mut self) -> Vec<u8> {
        let rest = self.bytes[self.at..].to_vec();
        self.at = self.bytes.len();
        rest
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn server_round_trip(frame: ServerFrame) {
        let mut bytes = Vec::new();
        frame.encode(&mut bytes).unwrap();
        let mut input = bytes.as_slice();
        assert_eq!(ServerFrame::read(&mut input).unwrap(), Some(frame));
        assert!(input.is_empty(), "one frame, all its bytes");
    }

    fn client_round_trip(frame: ClientFrame) {
        let mut bytes = Vec::new();
        frame.encode(&mut bytes).unwrap();
        let mut input = bytes.as_slice();
        assert_eq!(ClientFrame::read(&mut input).unwrap(), Some(frame));
        assert!(input.is_empty());
    }

    #[test]
    fn every_frame_kind_crosses_the_wire_unchanged() {
        server_round_trip(ServerFrame::Output {
            seq: 41,
            bytes: b"hello\r\n".to_vec(),
        });
        server_round_trip(ServerFrame::Snapshot {
            through_seq: 40,
            total: 9,
            offset: 3,
            data: b"{\"a\":1}".to_vec(),
        });
        server_round_trip(ServerFrame::Lease { holder: 7 });
        server_round_trip(ServerFrame::Size {
            seq: 42,
            cols: 132,
            rows: 43,
        });
        server_round_trip(ServerFrame::Exit { status: -9 });
        server_round_trip(ServerFrame::Pong { token: u64::MAX });
        client_round_trip(ClientFrame::Input {
            bytes: b"ls\r".to_vec(),
        });
        client_round_trip(ClientFrame::Resize {
            cols: 80,
            rows: 24,
            cell_px_w: 9,
            cell_px_h: 18,
        });
        client_round_trip(ClientFrame::Ack { seq: 42 });
        client_round_trip(ClientFrame::Ping { token: 3 });
    }

    #[test]
    fn the_wire_bytes_are_the_agreed_layout() {
        let mut bytes = Vec::new();
        ServerFrame::Output {
            seq: 0x0102,
            bytes: b"ab".to_vec(),
        }
        .encode(&mut bytes)
        .unwrap();
        assert_eq!(
            bytes,
            [0x01, 10, 0, 0, 0, 0x02, 0x01, 0, 0, 0, 0, 0, 0, b'a', b'b']
        );
        let mut input = Vec::new();
        ClientFrame::Input {
            bytes: b"q".to_vec(),
        }
        .encode(&mut input)
        .unwrap();
        assert_eq!(input, [0x81, 1, 0, 0, 0, b'q'], "a key costs six bytes");
    }

    #[test]
    fn large_output_and_snapshots_span_frames_within_the_cap() {
        let output = vec![b'x'; MAX_PAYLOAD * 2 + 5];
        let frames = output_frames(9, &output);
        assert_eq!(frames.len(), 3);
        let mut joined = Vec::new();
        for frame in &frames {
            let mut bytes = Vec::new();
            frame.encode(&mut bytes).unwrap();
            assert!(bytes.len() - HEADER <= MAX_PAYLOAD);
            let ServerFrame::Output { seq, bytes } = frame else {
                panic!("output");
            };
            assert_eq!(*seq, 9);
            joined.extend_from_slice(bytes);
        }
        assert_eq!(joined, output);

        let state = vec![b'{'; MAX_PAYLOAD + 100];
        let frames = snapshot_frames(12, &state);
        let mut joined = Vec::new();
        for frame in &frames {
            let ServerFrame::Snapshot {
                through_seq,
                total,
                offset,
                data,
            } = frame
            else {
                panic!("snapshot");
            };
            assert_eq!((*through_seq, *total), (12, state.len() as u64));
            assert_eq!(*offset, joined.len() as u64, "pieces arrive in order");
            joined.extend_from_slice(data);
        }
        assert_eq!(joined, state);
        let ServerFrame::Snapshot {
            offset,
            data,
            total,
            ..
        } = frames.last().unwrap()
        else {
            panic!("snapshot");
        };
        assert_eq!(
            offset + data.len() as u64,
            *total,
            "the last piece ends the state"
        );
    }

    #[test]
    fn a_short_oversized_or_unknown_frame_is_refused() {
        // A clean end before a frame is the end of the stream.
        assert_eq!(ServerFrame::read(&mut [].as_slice()).unwrap(), None);
        // A header cut short is an error, not an end.
        assert!(ServerFrame::read(&mut [0x01, 2].as_slice()).is_err());
        // A length past the cap is refused before its payload is read.
        let mut huge = vec![0x81];
        huge.extend_from_slice(&((MAX_PAYLOAD + 1) as u32).to_le_bytes());
        assert!(ClientFrame::read(&mut huge.as_slice()).is_err());
        // A payload too short for its kind.
        assert!(ClientFrame::read(&mut [0x83, 2, 0, 0, 0, 1, 2].as_slice()).is_err());
        // A kind no one defined.
        assert!(ClientFrame::read(&mut [0x99, 0, 0, 0, 0].as_slice()).is_err());
        // Nothing encodes past the cap.
        let mut out = Vec::new();
        assert!(ClientFrame::Input {
            bytes: vec![0; MAX_PAYLOAD + 1]
        }
        .encode(&mut out)
        .is_err());
    }

    #[test]
    fn frames_split_across_reads_are_taken_whole() {
        let mut wire = Vec::new();
        ClientFrame::Input {
            bytes: b"echo".to_vec(),
        }
        .encode(&mut wire)
        .unwrap();
        ClientFrame::Ack { seq: 5 }.encode(&mut wire).unwrap();
        let mut buffer = Vec::new();
        let mut taken = Vec::new();
        // One byte at a time, as a slow socket might deliver them.
        for byte in wire {
            buffer.push(byte);
            while let Some(frame) = take_client_frame(&mut buffer).unwrap() {
                taken.push(frame);
            }
        }
        assert_eq!(
            taken,
            [
                ClientFrame::Input {
                    bytes: b"echo".to_vec()
                },
                ClientFrame::Ack { seq: 5 }
            ]
        );
        assert!(buffer.is_empty());
    }
}
