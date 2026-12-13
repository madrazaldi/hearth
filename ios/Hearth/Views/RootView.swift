import SwiftUI

struct RootView: View {
    @Environment(Store.self) private var store
    @Environment(\.colorScheme) private var scheme

    var body: some View {
        Group {
            if let error = store.openError {
                ContentUnavailableView("Hearth couldn't start", systemImage: "exclamationmark.triangle", description: Text(error))
            } else if let snap = store.snapshot {
                if snap.welcoming, let w = snap.welcome {
                    WelcomeView(welcome: w)
                } else {
                    MainView(snap: snap)
                }
            } else {
                ProgressView()
            }
        }
        .tint(Palette.brand)
        .preferredColorScheme(colorScheme)
        .onChange(of: scheme, initial: true) { _, s in
            store.dark = s == .dark
            store.refreshMessages()
        }
        .overlay(alignment: .top) { Toasts() }
        .sheet(item: Binding(get: { store.sharing.map(Shared.init) }, set: { if $0 == nil { store.sharing = nil } })) { s in
            ShareSheet(items: [s.url])
        }
    }

    private var colorScheme: ColorScheme? {
        switch store.snapshot?.settings.theme {
        case "dark": return .dark
        case "light": return .light
        default: return nil
        }
    }

    private struct Shared: Identifiable {
        let url: URL
        var id: URL { url }
    }
}

/// The sidebar and the open buffer, plus the panels the model opens.
struct MainView: View {
    @Environment(Store.self) private var store
    let snap: Snapshot
    @State private var selection: BufID?
    // `-sidebar` starts with the sidebar out on iPad, for screenshots.
    @State private var visibility: NavigationSplitViewVisibility = ProcessInfo.processInfo.arguments.contains("-sidebar") ? .all : .automatic

    var body: some View {
        NavigationSplitView(columnVisibility: $visibility) {
            SidebarView(snap: snap, selection: $selection)
                .navigationSplitViewColumnWidth(min: 260, ideal: 300, max: 360)
        } detail: {
            if snap.active != nil, selection != nil || !isCompact {
                ChatView(snap: snap)
            } else {
                ContentUnavailableView("No conversation open", systemImage: "bubble.left.and.bubble.right",
                                       description: Text("Pick a channel or conversation from the sidebar."))
            }
        }
        .onChange(of: snap.active, initial: true) { _, a in
            // The model moved (a jump, the switcher, a notification): follow it.
            if a != selection { selection = a }
        }
        .onChange(of: store.jumps) { _, _ in
            // A jump within the open buffer leaves `active` as it was; on iPhone, show it anyway.
            if let a = snap.active { selection = a }
        }
        .onChange(of: selection) { _, s in
            if let s, s != snap.active { store.act("open_buffer", ["id": s.json]) }
            store.chatVisible = s != nil
        }
        .sheet(isPresented: flag(snap.switcherOpen, "toggle_switcher")) { SwitcherView() }
        .sheet(isPresented: flag(snap.searchOpen, "search_close")) { SearchPanel() }
        .sheet(isPresented: flag(snap.mentionsOpen, "toggle_mentions")) { MentionsPanel() }
        .sheet(isPresented: flag(snap.browserOpen, "browser_close")) { ChannelBrowser() }
        .sheet(isPresented: flag(snap.settingsOpen != nil, "close_settings")) { SettingsView(snap: snap) }
        .keyboardShortcuts()
    }

    private var isCompact: Bool { UIDevice.current.userInterfaceIdiom == .phone }

    /// A sheet shown while the model says so; dismissing it tells the model.
    private func flag(_ on: Bool, _ close: String) -> Binding<Bool> {
        Binding(get: { on }, set: { if !$0 && on { store.act(close) } })
    }
}

/// Hardware keyboard shortcuts, as on the desktop (⌘K, ⌘⇧F, ⌥↑/↓ ...).
private struct KeyboardShortcuts: ViewModifier {
    @Environment(Store.self) private var store

    func body(content: Content) -> some View {
        content.background {
            Group {
                Button("Jump to…") { store.act("toggle_switcher") }.keyboardShortcut("k", modifiers: .command)
                Button("Search") { store.act("search_open") }.keyboardShortcut("f", modifiers: [.command, .shift])
                Button("Mentions") { store.act("toggle_mentions") }.keyboardShortcut("a", modifiers: [.command, .shift])
                Button("Previous buffer") { store.act("step", ["delta": -1]) }.keyboardShortcut(.upArrow, modifiers: .option)
                Button("Next buffer") { store.act("step", ["delta": 1]) }.keyboardShortcut(.downArrow, modifiers: .option)
                Button("Previous unread") { store.act("step", ["delta": -1, "unread_only": true]) }.keyboardShortcut(.upArrow, modifiers: [.option, .shift])
                Button("Next unread") { store.act("step", ["delta": 1, "unread_only": true]) }.keyboardShortcut(.downArrow, modifiers: [.option, .shift])
                Button("Settings") { store.act("open_settings", ["tab": "appearance"]) }.keyboardShortcut(",", modifiers: .command)
            }
            .opacity(0)
            .accessibilityHidden(true)
        }
    }
}

extension View {
    func keyboardShortcuts() -> some View { modifier(KeyboardShortcuts()) }
}

/// Short-lived messages from the model, newest last.
struct Toasts: View {
    @Environment(Store.self) private var store

    var body: some View {
        VStack(spacing: 8) {
            ForEach(store.snapshot?.toasts ?? []) { t in
                HStack(spacing: 10) {
                    Image(systemName: t.error ? "exclamationmark.circle.fill" : "info.circle.fill")
                        .foregroundStyle(t.error ? Palette.destructive : Palette.brand)
                    Text(t.text).font(.subheadline).foregroundStyle(Palette.text)
                    if let action = t.action {
                        Button(action) { store.act("toast_action", ["id": t.id]) }.font(.subheadline.weight(.semibold))
                    }
                    Button { store.act("dismiss_toast", ["id": t.id]) } label: { Image(systemName: "xmark").font(.caption) }
                        .foregroundStyle(Palette.mutedText)
                        .accessibilityLabel("Dismiss")
                }
                .padding(.horizontal, 14)
                .padding(.vertical, 10)
                .background(.regularMaterial, in: RoundedRectangle(cornerRadius: 12))
                .shadow(radius: 6, y: 2)
                .transition(.move(edge: .top).combined(with: .opacity))
            }
        }
        .padding(.top, 8)
        .padding(.horizontal)
        .animation(.snappy, value: store.snapshot?.toasts.map(\.id) ?? [])
    }
}

/// The system share sheet.
struct ShareSheet: UIViewControllerRepresentable {
    let items: [Any]

    func makeUIViewController(context: Context) -> UIActivityViewController {
        UIActivityViewController(activityItems: items, applicationActivities: nil)
    }

    func updateUIViewController(_ vc: UIActivityViewController, context: Context) {}
}
