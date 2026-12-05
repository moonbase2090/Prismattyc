// SPDX-License-Identifier: MIT
// Measures the main display's real refresh rate with a display link for three seconds.
import AppKit
import CoreVideo
var count = 0, first: UInt64 = 0, last: UInt64 = 0
var link: CVDisplayLink?
CVDisplayLinkCreateWithCGDisplay(CGMainDisplayID(), &link)
CVDisplayLinkSetOutputHandler(link!) { _, _, out, _, _ in
    let t = out.pointee.hostTime
    if first == 0 { first = t }
    last = t; count += 1
    return kCVReturnSuccess
}
CVDisplayLinkStart(link!)
RunLoop.main.run(until: Date(timeIntervalSinceNow: 3))
CVDisplayLinkStop(link!)
var tb = mach_timebase_info_data_t(); mach_timebase_info(&tb)
let secs = Double(last - first) * Double(tb.numer) / Double(tb.denom) / 1e9
print("display link ticks=\(count) span=\(String(format: "%.3f", secs))s hz=\(String(format: "%.1f", Double(count - 1) / secs))")
let m = CGDisplayCopyDisplayMode(CGMainDisplayID())!
print("mode \(m.pixelWidth)x\(m.pixelHeight) refreshRate=\(m.refreshRate) maxFPS=\(NSScreen.main!.maximumFramesPerSecond)")
