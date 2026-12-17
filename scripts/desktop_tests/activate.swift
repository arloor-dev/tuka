import AppKit

// Target only the child launched by this test. Never click or send system keys.
if let pid = pid_t(CommandLine.arguments[1]) {
    for _ in 0..<40 {
        if let app = NSRunningApplication(processIdentifier: pid) {
            if app.isTerminated || app.isActive { break }
            app.activate(options: [.activateIgnoringOtherApps])
        }
        Thread.sleep(forTimeInterval: 0.05)
    }
}
