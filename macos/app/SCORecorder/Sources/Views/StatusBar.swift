import AppKit
import SwiftUI

/// Menu-bar status item (QuickRecorder-style): idle = record glyph;
/// recording = red icon + live elapsed "00:18" text.
/// Left-click = start/stop, right-click = control menu.
/// Manual NSStatusItem because MenuBarExtra needs macOS 13 and our
/// floor is 12.3.
@MainActor
final class StatusBarController: NSObject {
    static let shared = StatusBarController()

    private var item: NSStatusItem?
    private weak var model: RecordingViewModel?
    private var timer: Timer?

    func install(model: RecordingViewModel) {
        guard item == nil else { return }
        self.model = model
        let it = NSStatusBar.system.statusItem(
            withLength: NSStatusItem.variableLength)
        it.button?.image = NSImage(
            systemSymbolName: "record.circle",
            accessibilityDescription: "SCO Recorder")
        it.button?.imagePosition = .imageLeft
        it.button?.target = self
        it.button?.action = #selector(clicked)
        it.button?.sendAction(on: [.leftMouseUp, .rightMouseUp])
        item = it
        timer = Timer.scheduledTimer(
            withTimeInterval: 1, repeats: true) { [weak self] _ in
            let me = self
            Task { @MainActor in me?.tick() }
        }
        tick()
    }

    private func tick() {
        guard let m = model, let b = item?.button else { return }
        switch m.state {
        case .recording, .paused:
            b.title = " \(m.elapsedText)"
            b.image = NSImage(
                systemSymbolName: "stop.circle.fill",
                accessibilityDescription: "Recording")
            b.image?.isTemplate = false
            b.contentTintColor = .systemRed
        default:
            b.title = ""
            b.image = NSImage(
                systemSymbolName: "record.circle",
                accessibilityDescription: "SCO Recorder")
            b.image?.isTemplate = true
            b.contentTintColor = nil
        }
    }

    @objc private func clicked() {
        guard let ev = NSApp.currentEvent, let m = model else { return }
        if ev.type == .rightMouseUp {
            showMenu(m)
            return
        }
        if m.canStop { m.stop() } else if m.canStart { m.start() }
        tick()
    }

    private func showMenu(_ m: RecordingViewModel) {
        let menu = NSMenu()
        let rec = NSMenuItem(
            title: m.canStop ? "Stop Recording" : "Start Recording",
            action: #selector(toggleRecord), keyEquivalent: "")
        rec.target = self
        rec.isEnabled = m.canStart || m.canStop
        menu.addItem(rec)

        let pause = NSMenuItem(
            title: m.state == .paused ? "Resume" : "Pause",
            action: #selector(togglePause), keyEquivalent: "")
        pause.target = self
        pause.isEnabled = m.canPause || m.canResume
        menu.addItem(pause)
        menu.addItem(.separator())

        let win = NSMenuItem(
            title: "Show Main Window",
            action: #selector(showWindow), keyEquivalent: "")
        win.target = self
        menu.addItem(win)

        let bar = NSMenuItem(
            title: QuickActionPanelController.shared.isVisible
                ? "Hide Quick Bar" : "Show Quick Bar",
            action: #selector(toggleBar), keyEquivalent: "")
        bar.target = self
        menu.addItem(bar)
        menu.addItem(.separator())

        let quit = NSMenuItem(
            title: "Quit", action: #selector(quitApp), keyEquivalent: "q")
        quit.target = self
        menu.addItem(quit)

        item?.menu = menu
        item?.button?.performClick(nil)
        item?.menu = nil
    }

    @objc private func toggleRecord() {
        guard let m = model else { return }
        m.canStop ? m.stop() : m.start()
        tick()
    }
    @objc private func togglePause() {
        guard let m = model else { return }
        m.canPause ? m.pause() : m.resume()
        tick()
    }
    @MainActor @objc private func showWindow() {
        NSApp.activate(ignoringOtherApps: true)
        NSApp.windows.first { !($0 is NSPanel) }?
            .makeKeyAndOrderFront(nil)
    }
    @objc private func toggleBar() {
        guard let m = model else { return }
        QuickActionPanelController.shared.toggle(model: m)
    }
    @objc private func quitApp() { NSApp.terminate(nil) }
}
