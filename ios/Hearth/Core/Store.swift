import Foundation
import ImageIO
import Observation
import SwiftUI
import UIKit
import UserNotifications

/// The app's one link to Hearth: holds the latest snapshot, refreshes it when
/// the Rust side reports a change, and performs what it asks of the OS.
@MainActor
@Observable
final class Store {
    private(set) var snapshot: Snapshot?
    private(set) var messages: MessagesView?
    private(set) var openError: String?
    /// Files the engine wrote (exports), waiting for the share sheet.
    var sharing: URL?

    /// How many rows of the open buffer to read; grows as the user scrolls back.
    var messageLimit = 150
    /// The text filter in the chat header.
    var filter = ""
    var dark = true
    /// The chat view is on screen (on iPhone the sidebar can cover it). Only then are the open
    /// buffer's lines marked read and kept from notifying.
    var chatVisible = true {
        didSet {
            guard chatVisible != oldValue else { return }
            // Leaving the chat drops its filter, as switching buffers does.
            if !chatVisible { filter = "" }
            act("set_chat_visible", ["visible": chatVisible])
        }
    }
    /// A row a jump asked for, kept until the message list has scrolled to it.
    var pendingFocus: String?
    /// Bumped by calls that open a buffer, so an iPhone showing the sidebar follows to it
    /// even when the model's open buffer did not change.
    private(set) var jumps = 0
    @ObservationIgnored private var focusSent: Bool?

    @ObservationIgnored private var bridge: Bridge?
    @ObservationIgnored private var refreshQueued = false
    @ObservationIgnored private var images: [String: UIImage] = [:]
    @ObservationIgnored private var imageMisses: Set<String> = []
    /// Bumped when a picture arrives, so views that wanted it redraw.
    private(set) var imageRev = 0
    @ObservationIgnored private var backgroundedAt: Date?

    static let shared = Store()

    private init() {}

    var isOpen: Bool { bridge != nil }

    /// Open the engine (or the scripted demo with `-mock`).
    func open() {
        guard bridge == nil else { return }
        let args = ProcessInfo.processInfo.arguments
        let env = ProcessInfo.processInfo.environment
        func arg(_ name: String) -> String? {
            if let v = env["HEARTH_\(name.uppercased())"], !v.isEmpty { return v }
            guard let i = args.firstIndex(of: "-\(name)"), i + 1 < args.count else { return nil }
            return args[i + 1]
        }
        let support = FileManager.default.urls(for: .applicationSupportDirectory, in: .userDomainMask)[0].appendingPathComponent("Hearth")
        var options: [String: Any] = [
            "configDir": support.path,
            "dataDir": support.path,
            "mock": args.contains("-mock") || env["HEARTH_MOCK"] != nil,
            "empty": args.contains("-empty") || env["HEARTH_EMPTY"] != nil,
        ]
        for key in ["theme", "layout", "view", "buffer", "query", "tab", "server"] {
            if let v = arg(key) { options[key] = v }
        }
        do {
            bridge = try Bridge(options: options) { [weak self] in
                Task { @MainActor in self?.scheduleRefresh() }
            }
            refresh()
        } catch {
            openError = "\(error)"
        }
    }

    // ── Calls ───────────────────────────────────────────────

    /// Run a call, then read what changed.
    @discardableResult
    func act(_ op: String, _ args: [String: Any] = [:]) -> [String: Any] {
        guard let bridge else { return [:] }
        var request = args
        request["op"] = op
        let reply = bridge.call(request)
        refresh()
        if Self.navigating.contains(op) || joinedOpen(op, args) { jumps += 1 }
        return reply
    }

    private static let navigating: Set<String> = [
        "switcher_choose", "search_choose", "open_mention", "notification_tapped", "jump_to_reply", "step", "open_query",
    ]

    /// A join of the channel already open. A new one becomes the open buffer only once the
    /// server confirms it, and the change of open buffer navigates then.
    private func joinedOpen(_ op: String, _ args: [String: Any]) -> Bool {
        guard op == "join" || op == "browser_join", let name = (args["channel"] ?? args["name"]) as? String,
              let active = snapshot?.active else { return false }
        return active.key.caseInsensitiveCompare(name) == .orderedSame
    }

    /// The app came to the front or left it: presence (auto-away), whatever screen is showing.
    private func setFocused(_ focused: Bool) {
        guard focused != focusSent else { return }
        focusSent = focused
        act("set_focused", ["focused": focused])
    }

    /// A read that returns view data.
    func read<T: Decodable>(_ op: String, _ args: [String: Any] = [:], as type: T.Type) -> T? {
        var request = args
        request["op"] = op
        return bridge?.call(request, as: type)
    }

    private func scheduleRefresh() {
        guard !refreshQueued else { return }
        refreshQueued = true
        // Bursts of engine events arrive together; one read covers them.
        DispatchQueue.main.asyncAfter(deadline: .now() + 0.03) { [weak self] in
            guard let self else { return }
            self.refreshQueued = false
            self.refresh()
        }
    }

    func refresh() {
        guard let bridge, let snap = bridge.call(["op": "snapshot"], as: Snapshot.self) else { return }
        let outbox = snap.outbox
        snapshot = snap
        refreshMessages()
        for effect in outbox {
            perform(effect)
        }
    }

    func refreshMessages() {
        guard let bridge, snapshot?.active != nil, snapshot?.welcoming == false else {
            messages = nil
            return
        }
        // The filter belongs to the buffer it was typed in, as on the desktop.
        if snapshot?.active != messages?.buffer {
            filter = ""
        }
        let next = bridge.call(["op": "messages", "limit": messageLimit, "filter": filter, "dark": dark], as: MessagesView.self)
        if next?.buffer != messages?.buffer {
            messageLimit = 150
        }
        // A jump widened the window to reach its row; the model hands the row over once, so
        // keep the window wide and the row until the list has scrolled there.
        if let n = next, let f = n.focus {
            messageLimit = max(messageLimit, n.rows.count)
            pendingFocus = f
        }
        messages = next
    }

    // ── The OS ──────────────────────────────────────────────

    private func perform(_ effect: OsEffect) {
        switch effect {
        case .notify(let title, let body, let tag):
            Notifications.post(title: title, body: body, tag: tag)
        case .badge(let count):
            UNUserNotificationCenter.current().setBadgeCount(count)
        case .openUrl(let url):
            Links.openExternal(url)
        case .copy(let text):
            UIPasteboard.general.string = text
        case .fileReady(let path):
            sharing = URL(fileURLWithPath: path)
        case .unknown:
            break
        }
    }

    func scenePhase(_ phase: ScenePhase) {
        guard isOpen else { return }
        switch phase {
        case .active:
            setFocused(true)
            // iOS suspends the app in the background, and its sockets rarely survive a long stay.
            if let at = backgroundedAt, Date().timeIntervalSince(at) > 30 {
                act("resume")
            }
            backgroundedAt = nil
        case .background:
            backgroundedAt = Date()
            setFocused(false)
            // iOS may end a suspended app without warning: write the debounced drafts and settings now.
            act("flush_saves")
        default:
            setFocused(false)
        }
    }

    // ── Pictures ────────────────────────────────────────────

    /// An avatar or preview picture the engine fetched, decoded once and kept.
    func image(_ url: String) -> UIImage? {
        _ = imageRev
        if let hit = images[url] { return hit }
        if imageMisses.contains(url) { return nil }
        guard let reply = bridge?.call(["op": "image", "url": url]),
              let b64 = reply["data"] as? String, let data = Data(base64Encoded: b64) else {
            imageMisses.insert(url)
            // It may still be loading; ask again after the next change.
            DispatchQueue.main.asyncAfter(deadline: .now() + 1) { [weak self] in self?.imageMisses.remove(url) }
            return nil
        }
        let image = Self.decode(data)
        if let image {
            if images.count > 400 { images.removeAll() }
            images[url] = image
        }
        return image
    }

    /// The raw bytes of a picture, for saving and sharing.
    func imageData(_ url: String) -> Data? {
        guard let reply = bridge?.call(["op": "image", "url": url]), let b64 = reply["data"] as? String else { return nil }
        return Data(base64Encoded: b64)
    }

    /// Decodes animations as animated images, and everything else as stills.
    static func decode(_ data: Data) -> UIImage? {
        guard let source = CGImageSourceCreateWithData(data as CFData, nil) else { return UIImage(data: data) }
        let count = CGImageSourceGetCount(source)
        guard count > 1 else { return UIImage(data: data) }
        var frames: [UIImage] = []
        var duration = 0.0
        for i in 0..<min(count, 200) {
            guard let cg = CGImageSourceCreateImageAtIndex(source, i, nil) else { continue }
            frames.append(UIImage(cgImage: cg))
            let props = CGImageSourceCopyPropertiesAtIndex(source, i, nil) as? [CFString: Any]
            let gif = props?[kCGImagePropertyGIFDictionary] as? [CFString: Any]
            let webp = props?[kCGImagePropertyWebPDictionary] as? [CFString: Any]
            let delay = (gif?[kCGImagePropertyGIFUnclampedDelayTime] ?? gif?[kCGImagePropertyGIFDelayTime]
                ?? webp?[kCGImagePropertyWebPUnclampedDelayTime] ?? webp?[kCGImagePropertyWebPDelayTime]) as? Double ?? 0.1
            duration += max(delay, 0.02)
        }
        return UIImage.animatedImage(with: frames, duration: duration) ?? frames.first
    }
}

/// Links leave the app only for web, mail and phone; `irc://` is handled inside (as on the desktop).
enum Links {
    static func openExternal(_ url: String) {
        guard let u = URL(string: url), let scheme = u.scheme?.lowercased(), ["http", "https", "mailto", "tel"].contains(scheme) else { return }
        UIApplication.shared.open(u)
    }
}

/// Local notifications for mentions and private messages.
enum Notifications {
    static func requestPermission() {
        UNUserNotificationCenter.current().requestAuthorization(options: [.alert, .sound, .badge]) { _, _ in }
    }

    static func post(title: String, body: String, tag: UInt64) {
        let content = UNMutableNotificationContent()
        content.title = title
        content.body = body
        content.sound = .default
        content.userInfo = ["tag": String(tag)]
        let request = UNNotificationRequest(identifier: "hearth-\(tag)", content: content, trigger: nil)
        UNUserNotificationCenter.current().add(request)
    }
}
