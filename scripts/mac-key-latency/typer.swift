// SPDX-License-Identifier: MIT
// Posts COUNT key presses to PID with jittered gaps, so frames and keys do not phase-lock.
// usage: typer PID COUNT
import CoreGraphics
let a = CommandLine.arguments
let pid = pid_t(a[1])!, count = Int(a[2])!
var seed: UInt64 = 0x9E3779B97F4A7C15
func next() -> UInt64 { seed ^= seed << 13; seed ^= seed >> 7; seed ^= seed << 17; return seed }
let codes: [CGKeyCode] = [0,1,2,3,5,4,38,40,37,45,46,31,35,12,15,17,32,34,9,13,7,16,6,8,14,11] // a s d f g h j k l ...
for i in 0..<count {
    let c = codes[i % codes.count]
    let down = CGEvent(keyboardEventSource: nil, virtualKey: c, keyDown: true)!
    let up = CGEvent(keyboardEventSource: nil, virtualKey: c, keyDown: false)!
    down.postToPid(pid)
    usleep(8000)
    up.postToPid(pid)
    usleep(useconds_t(90_000 + next() % 140_000))
}
