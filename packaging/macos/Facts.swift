// What only a program with a main loop hears from macOS. The host has none, so it is told.
import AppKit

final class Facts {
    var send: (String) -> Void = { _ in }
    private var last: [String] = []

    init() {
        NotificationCenter.default.addObserver(
            forName: NSApplication.didChangeScreenParametersNotification, object: nil, queue: .main
        ) { [weak self] _ in self?.tell() }
    }
    /// Sends what changed. A host that just started knows nothing yet.
    func tell(all: Bool = false) {
        let now = [displays()]
        for line in now where all || !last.contains(line) { send(line) }
        last = now
    }
    private func displays() -> String {
        let key = NSDeviceDescriptionKey("NSScreenNumber")
        return (["displays"] + NSScreen.screens.compactMap { screen in
            guard let id = screen.deviceDescription[key] as? NSNumber else { return nil }
            return "\(id)=\(screen.maximumPotentialExtendedDynamicRangeColorComponentValue)"
        }).joined(separator: " ")
    }
}
