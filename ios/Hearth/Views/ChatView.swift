import SwiftUI

/// Who the nick sheet is about.
struct NickTarget: Identifiable, Hashable {
    let nick: String
    var id: String { nick }
}

/// A picture for the full-screen viewer.
struct ViewedImage: Identifiable, Hashable {
    let url: String
    var id: String { url }
}

/// Which message the emoji picker reacts to.
struct ReactTarget: Identifiable, Hashable {
    let line: UInt64
    var id: UInt64 { line }
}

/// The open buffer: header, messages and composer.
struct ChatView: View {
    @Environment(Store.self) private var store
    let snap: Snapshot
    @State private var nick: NickTarget?
    @State private var image: ViewedImage?
    @State private var reacting: ReactTarget?
    @State private var filtering = false
    @State private var showMembers = false
    @State private var showTopic = false

    var body: some View {
        VStack(spacing: 0) {
            if let notice = snap.notice {
                HStack(spacing: 8) {
                    if notice.busy { ProgressView().controlSize(.small) }
                    Text(notice.text).font(.footnote)
                    Spacer()
                }
                .padding(.horizontal)
                .padding(.vertical, 6)
                .background(Palette.warn.opacity(0.15))
                .foregroundStyle(Palette.text)
            }
            if filtering {
                FilterBar(filtering: $filtering)
            }
            MessageList(nick: $nick, image: $image, reacting: $reacting)
            if let c = snap.composer {
                ComposerBar(composer: c, reacting: $reacting)
            }
        }
        .background(Palette.background)
        .navigationBarTitleDisplayMode(.inline)
        .toolbar { toolbar }
        .environment(\.openURL, OpenURLAction { url in handle(url) })
        .sheet(item: $nick) { t in NickSheet(nick: t.nick) }
        .sheet(item: $reacting) { t in
            EmojiPicker { e in store.act("react", ["line": t.line, "emoji": e]) }
        }
        .sheet(isPresented: $showMembers) { MembersSheet(nick: $nick) }
        .sheet(isPresented: Binding(get: { snap.channelInfoOpen }, set: { if !$0 && snap.channelInfoOpen { store.act("toggle_channel_info") } })) {
            ChannelInfoSheet()
        }
        .sheet(isPresented: $showTopic) { TopicSheet(header: snap.header) }
        // The store drops the filter itself when the buffer changes; hide its bar too.
        .onChange(of: filtering) { _, on in if !on { clearFilter() } }
        .onChange(of: snap.active) { _, _ in filtering = false }
        .fullScreenCover(item: $image) { i in ImageViewer(url: i.url) }
    }

    @ToolbarContentBuilder private var toolbar: some ToolbarContent {
        if let h = snap.header {
            ToolbarItem(placement: .principal) {
                Button { if h.topic != nil { showTopic = true } } label: {
                    VStack(spacing: 0) {
                        HStack(spacing: 4) {
                            if h.kind == "query", let online = h.online {
                                Circle().fill(online ? Palette.ok : Palette.mutedText).frame(width: 7, height: 7)
                            }
                            Text(h.title).font(.headline).lineLimit(1)
                        }
                        if let sub = h.topic.map({ plainTopic($0) }) ?? h.subtitle {
                            Text(sub).font(.caption).foregroundStyle(Palette.mutedText).lineLimit(1)
                        }
                    }
                    .foregroundStyle(Palette.text)
                    // A long topic would otherwise run under the toolbar's buttons.
                    .frame(maxWidth: 200)
                }
                .accessibilityLabel(h.title)
                .accessibilityHint(h.topic == nil ? "" : "Shows the topic")
            }
            ToolbarItemGroup(placement: .topBarTrailing) {
                if h.kind == "channel" {
                    Button { showMembers.toggle() } label: { Image(systemName: "person.2") }
                        .keyboardShortcut("m", modifiers: [.command, .shift])
                        .accessibilityLabel("Members, \(h.memberCount)")
                }
                Menu {
                    Button { filtering.toggle() } label: { Label("Filter messages", systemImage: "line.3.horizontal.decrease") }
                    Button { store.act("search_open") } label: { Label("Search", systemImage: "magnifyingglass") }
                        .disabled(!snap.canSearch)
                    if h.kind == "channel" {
                        Button { store.act("toggle_channel_info") } label: { Label("Channel info", systemImage: "info.circle") }
                    }
                    if h.kind == "query" {
                        Button { nick = NickTarget(nick: h.title) } label: { Label("Profile", systemImage: "person.crop.circle") }
                    }
                    Button { store.act("export", ["format": "text"]) } label: { Label("Export log", systemImage: "square.and.arrow.up") }
                    Divider()
                    BufferMenu(id: h.id, kind: h.kind, joined: h.joined, pinned: h.pinned, level: h.level)
                } label: {
                    Image(systemName: "ellipsis.circle")
                }
                .accessibilityLabel("Buffer actions")
            }
        }
    }

    private func clearFilter() {
        guard !store.filter.isEmpty else { return }
        store.filter = ""
        store.refreshMessages()
    }

    private func plainTopic(_ t: String) -> String {
        snap.header?.topicSpans.map(\.text).joined() ?? t
    }

    /// Links in messages: channels and nicks stay in the app, the rest goes through the model.
    private func handle(_ url: URL) -> OpenURLAction.Result {
        switch url.scheme {
        case InAppLink.channelScheme:
            if let ch = InAppLink.value(url) { store.act("join", ["channel": ch]) }
        case InAppLink.nickScheme:
            if let n = InAppLink.value(url) { nick = NickTarget(nick: n) }
        default:
            store.act("open_url", ["url": url.absoluteString])
        }
        return .handled
    }
}

private struct FilterBar: View {
    @Environment(Store.self) private var store
    @Binding var filtering: Bool
    @FocusState private var focused: Bool

    var body: some View {
        @Bindable var store = store
        HStack {
            Image(systemName: "line.3.horizontal.decrease").foregroundStyle(Palette.mutedText)
            TextField("Filter this buffer", text: $store.filter)
                .focused($focused)
                .textInputAutocapitalization(.never)
                .autocorrectionDisabled()
                .onChange(of: store.filter) { _, _ in store.refreshMessages() }
            Button("Done") {
                store.filter = ""
                filtering = false
                store.refreshMessages()
            }
        }
        .padding(.horizontal)
        .padding(.vertical, 8)
        .background(.bar)
        .onAppear { focused = true }
    }
}

/// The topic in full, with who set it.
private struct TopicSheet: View {
    let header: HeaderView?
    @Environment(\.dismiss) private var dismiss

    var body: some View {
        NavigationStack {
            ScrollView {
                VStack(alignment: .leading, spacing: 12) {
                    Text(RichText.attributed(header?.topicSpans ?? [], size: 17)).textSelection(.enabled)
                    if let note = header?.topicNote {
                        Text(note).font(.footnote).foregroundStyle(Palette.mutedText)
                    }
                }
                .frame(maxWidth: .infinity, alignment: .leading)
                .padding()
            }
            .navigationTitle(header?.title ?? "Topic")
            .navigationBarTitleDisplayMode(.inline)
            .toolbar { ToolbarItem(placement: .confirmationAction) { Button("Done") { dismiss() } } }
        }
        .presentationDetents([.medium, .large])
    }
}

/// The open buffer's lines.
struct MessageList: View {
    @Environment(Store.self) private var store
    @Binding var nick: NickTarget?
    @Binding var image: ViewedImage?
    @Binding var reacting: ReactTarget?
    @State private var atBottom = true
    @State private var flash: UInt64?

    var body: some View {
        if let m = store.messages {
            ScrollViewReader { proxy in
                ScrollView {
                    LazyVStack(alignment: .leading, spacing: 0) {
                        Color.clear.frame(height: 1)
                            .onAppear { loadOlder(m, proxy) }
                        if m.rows.isEmpty {
                            Text(m.filtered ? "Nothing matches the filter." : "No messages yet.")
                                .font(.callout).foregroundStyle(Palette.mutedText)
                                .frame(maxWidth: .infinity).padding(.top, 40)
                        }
                        ForEach(m.rows) { row in
                            RowContent(row: row, layout: m.layout, nick: $nick, image: $image, reacting: $reacting, flash: m.flash)
                                .id(row.id)
                        }
                    }
                    .padding(.bottom, 8)
                }
                .defaultScrollAnchor(.bottom)
                .defaultScrollAnchor(.bottom, for: .sizeChanges)
                .scrollDismissesKeyboard(.interactively)
                .onScrollGeometryChange(for: Bool.self) { g in
                    // In content coordinates, so the bars' insets don't count.
                    g.visibleRect.maxY >= g.contentSize.height - 60
                } action: { _, bottom in
                    atBottom = bottom
                    store.act("viewport", ["at_bottom": bottom, "near_top": false, "filtering": m.filtered])
                }
                .onChange(of: store.pendingFocus, initial: true) { _, f in
                    guard let f else { return }
                    // After this layout pass, so a list that just appeared can scroll.
                    DispatchQueue.main.async {
                        withAnimation { proxy.scrollTo(f, anchor: .center) }
                        if store.pendingFocus == f { store.pendingFocus = nil }
                    }
                }
                .onChange(of: m.buffer) { _, _ in atBottom = true }
                // Rows grow after layout (previews, pictures) and a lazy list only estimates the
                // ones it has not drawn, so a list pinned to the newest line scrolls there again.
                .onChange(of: tail(m), initial: true) { _, _ in
                    guard atBottom, store.pendingFocus == nil, let last = m.rows.last?.id else { return }
                    DispatchQueue.main.async { proxy.scrollTo(last, anchor: .bottom) }
                }
                .overlay(alignment: .bottomTrailing) {
                    if !atBottom, let last = m.rows.last {
                        Button {
                            withAnimation { proxy.scrollTo(last.id, anchor: .bottom) }
                        } label: {
                            Label(m.unread > 0 ? "\(m.unread) new" : "Latest", systemImage: "arrow.down")
                                .font(.footnote.weight(.semibold))
                                .padding(.horizontal, 12).padding(.vertical, 8)
                                .background(.regularMaterial, in: Capsule())
                        }
                        .padding(12)
                    }
                }
            }
        } else {
            Spacer()
        }
    }

    /// What changes when the newest rows change size or new ones arrive.
    private func tail(_ m: MessagesView) -> String {
        let ready = m.rows.suffix(30).reduce(0) { n, row in
            switch row {
            case .line(_, _, let l): n + (l.preview?.ready == true ? 1 : 0) + l.reactions.count
            case .run(_, _, _, let ls): n + ls.count
            default: n
            }
        }
        return "\(m.buffer.conn)/\(m.buffer.key)/\(m.rows.count)/\(m.rows.last?.id ?? "")/\(ready)/\(store.imageRev)"
    }

    /// The top came into view: show rows already loaded, else ask for older history.
    private func loadOlder(_ m: MessagesView, _ proxy: ScrollViewProxy) {
        guard !m.rows.isEmpty, !m.filtered else { return }
        let anchor = m.rows.first?.id
        if m.skipped > 0 {
            store.messageLimit += 150
            store.refreshMessages()
        } else {
            store.act("viewport", ["at_bottom": false, "near_top": true, "filtering": false])
        }
        if let anchor {
            DispatchQueue.main.async { proxy.scrollTo(anchor, anchor: .top) }
        }
    }
}
