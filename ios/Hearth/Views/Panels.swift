import Photos
import SwiftUI

/// The open channel's members, grouped by rank.
struct MembersSheet: View {
    @Environment(Store.self) private var store
    @Environment(\.dismiss) private var dismiss
    @Binding var nick: NickTarget?
    @State private var query = ""

    var body: some View {
        NavigationStack {
            List {
                ForEach(rows) { row in
                    switch row {
                    case .head(let title, let count):
                        Text("\(title) — \(count)").font(.caption.weight(.semibold)).foregroundStyle(Palette.mutedText)
                            .listRowSeparator(.hidden)
                    case .member(let m):
                        Button {
                            dismiss()
                            DispatchQueue.main.asyncAfter(deadline: .now() + 0.35) { nick = NickTarget(nick: m.nick) }
                        } label: {
                            HStack(spacing: 10) {
                                Avatar(name: m.nick, url: m.avatar, color: m.color, size: 30).opacity(m.away ? 0.5 : 1)
                                VStack(alignment: .leading, spacing: 1) {
                                    HStack(spacing: 2) {
                                        Text(m.prefix).foregroundStyle(Palette.mutedText)
                                        Text(m.displayName ?? m.nick).foregroundStyle(m.color.map { Palette.rgb($0) } ?? Palette.text)
                                    }
                                    .font(.callout.weight(.medium))
                                    if let r = m.realname {
                                        Text(r).font(.caption).foregroundStyle(Palette.mutedText).lineLimit(1)
                                    }
                                }
                            }
                        }
                        .accessibilityLabel(m.label)
                    }
                }
            }
            .listStyle(.plain)
            .searchable(text: $query, prompt: "Find a member")
            .navigationTitle("Members")
            .navigationBarTitleDisplayMode(.inline)
            .toolbar { ToolbarItem(placement: .confirmationAction) { Button("Done") { dismiss() } } }
        }
    }

    private var rows: [MemberRow] {
        _ = store.snapshot?.rev
        return store.read("members", ["query": query, "dark": store.dark], as: [MemberRow].self) ?? []
    }
}

/// Everything about one person, and what can be done to them.
struct NickSheet: View {
    @Environment(Store.self) private var store
    @Environment(\.dismiss) private var dismiss
    let nick: String

    var body: some View {
        NavigationStack {
            if let m = menu {
                List {
                    Section {
                        HStack(spacing: 14) {
                            Avatar(name: m.nick, url: m.avatar, size: 56)
                            VStack(alignment: .leading, spacing: 3) {
                                Text(m.displayName ?? m.nick).font(.title3.weight(.semibold))
                                if m.displayName != nil { Text(m.nick).font(.subheadline).foregroundStyle(Palette.mutedText) }
                                if let online = m.online {
                                    Label(online ? (m.away ? "Away" : "Online") : "Offline", systemImage: "circle.fill")
                                        .font(.caption).foregroundStyle(online ? (m.away ? Palette.warn : Palette.ok) : Palette.mutedText)
                                }
                            }
                        }
                        if let r = m.realname { LabeledContent("Name", value: r) }
                        if let a = m.account { LabeledContent("Account", value: a) }
                        if let uh = m.userHost { LabeledContent("Address") { Text(uh).font(.caption.monospaced()) } }
                    }
                    if !m.isSelf {
                        Section {
                            action("Message", "bubble.left") { store.act("open_query", ["nick": m.nick]) }
                            action("Mention", "at") { store.act("mention", ["nick": m.nick]) }
                            action("Whois", "person.text.rectangle") { store.act("run", ["line": "/whois \(m.nick)"]) }
                            if m.canMonitor {
                                action(m.watched ? "Stop watching" : "Watch (online alerts)", m.watched ? "eye.slash" : "eye") {
                                    store.act("watch", ["nick": m.nick, "on": !m.watched])
                                }
                            }
                            action(m.ignored ? "Unignore" : "Ignore", m.ignored ? "speaker.wave.2" : "speaker.slash") {
                                store.act("ignore", ["mask": m.nick, "on": !m.ignored])
                            }
                        }
                    }
                    if m.canModerate {
                        Section("Moderation") {
                            action(m.isOp ? "Take operator" : "Make operator", "star") { mode("o", !m.isOp) }
                            action(m.isVoice ? "Take voice" : "Give voice", "megaphone") { mode("v", !m.isVoice) }
                            action("Kick", "figure.walk.departure", role: .destructive) { store.act("run", ["line": "/kick \(m.nick)"]) }
                            action("Ban \(m.banMask)", "nosign", role: .destructive) { store.act("run", ["line": "/ban \(m.banMask)"]) }
                        }
                    }
                }
                .navigationTitle(m.nick)
                .navigationBarTitleDisplayMode(.inline)
                .toolbar { ToolbarItem(placement: .confirmationAction) { Button("Done") { dismiss() } } }
            } else {
                ContentUnavailableView(nick, systemImage: "person.crop.circle.badge.questionmark", description: Text("Not in this conversation."))
            }
        }
        .presentationDetents([.medium, .large])
    }

    private var menu: NickMenuView? {
        _ = store.snapshot?.rev
        return store.read("nick_menu", ["nick": nick], as: NickMenuView.self)
    }

    private func mode(_ m: String, _ on: Bool) {
        let cmd = switch (m, on) {
        case ("o", true): "op"
        case ("o", false): "deop"
        case ("v", true): "voice"
        default: "devoice"
        }
        store.act("run", ["line": "/\(cmd) \(nick)"])
    }

    private func action(_ title: String, _ icon: String, role: ButtonRole? = nil, _ run: @escaping () -> Void) -> some View {
        Button(role: role) {
            run()
            dismiss()
        } label: {
            Label(title, systemImage: icon)
        }
    }
}

/// The channel's topic, modes, link and bans.
struct ChannelInfoSheet: View {
    @Environment(Store.self) private var store
    @Environment(\.dismiss) private var dismiss

    var body: some View {
        NavigationStack {
            if let info {
                List {
                    Section("Topic") {
                        if info.topic.isEmpty {
                            Text("No topic").foregroundStyle(Palette.mutedText)
                        } else {
                            Text(RichText.attributed(info.topicSpans, size: 16)).textSelection(.enabled)
                        }
                        if let note = info.topicNote { Text(note).font(.caption).foregroundStyle(Palette.mutedText) }
                    }
                    Section {
                        LabeledContent("Members", value: "\(info.members)")
                        if !info.modes.isEmpty { LabeledContent("Modes") { Text(info.modes).font(.body.monospaced()) } }
                        ForEach(info.modeNotes, id: \.self) { Text($0).font(.caption).foregroundStyle(Palette.mutedText) }
                        if let url = info.url {
                            Button { store.act("copy_text", ["text": url]) } label: {
                                LabeledContent("Link") { Text(url).font(.caption.monospaced()).lineLimit(1) }
                            }
                            ShareLink(item: url) { Label("Share link", systemImage: "square.and.arrow.up") }
                        }
                    }
                    Section {
                        ForEach(info.bans, id: \.self) { b in
                            VStack(alignment: .leading) {
                                Text(b.mask).font(.callout.monospaced())
                                if !b.note.isEmpty { Text(b.note).font(.caption).foregroundStyle(Palette.mutedText) }
                            }
                            .swipeActions {
                                if info.canModerate {
                                    Button("Unban", role: .destructive) { store.act("run", ["line": "/unban \(b.mask)"]) }
                                }
                            }
                        }
                        Button("Refresh ban list") { store.act("run", ["line": "/banlist"]) }
                    } header: {
                        Text("Bans")
                    } footer: {
                        if info.canModerate && !info.bans.isEmpty { Text("Swipe a ban to lift it.") }
                    }
                }
                .navigationTitle(info.name)
                .navigationBarTitleDisplayMode(.inline)
                .toolbar { ToolbarItem(placement: .confirmationAction) { Button("Done") { dismiss() } } }
            } else {
                ProgressView()
            }
        }
    }

    private var info: ChannelInfoView? {
        _ = store.snapshot?.rev
        return store.read("channel_info", ["dark": store.dark], as: ChannelInfoView.self)
    }
}

/// Jump to any buffer (⌘K); type a #channel to join it.
struct SwitcherView: View {
    @Environment(Store.self) private var store
    @State private var query = ""

    var body: some View {
        NavigationStack {
            List {
                ForEach(Array(rows.enumerated()), id: \.element.id) { i, r in
                    Button { store.act("switcher_choose", ["index": i]) } label: {
                        HStack {
                            Image(systemName: r.join != nil ? "plus" : r.kind == "query" ? "person" : r.kind == "server" ? "server.rack" : "number")
                                .foregroundStyle(Palette.mutedText).frame(width: 22)
                            Text(r.label).foregroundStyle(Palette.text)
                            if !r.place.isEmpty { Text(r.place).font(.caption).foregroundStyle(Palette.mutedText) }
                            Spacer()
                            if r.highlights > 0 { Badge(count: r.highlights, mention: true) } else if r.unread > 0 && !r.muted { Badge(count: r.unread) }
                        }
                    }
                }
            }
            .listStyle(.plain)
            .searchable(text: $query, placement: .navigationBarDrawer(displayMode: .always), prompt: "Jump to…")
            .onChange(of: query) { _, q in store.act("switcher_query", ["query": q]) }
            .onSubmit(of: .search) { store.act("switcher_choose", ["index": 0]) }
            .navigationTitle("Jump to")
            .navigationBarTitleDisplayMode(.inline)
            .toolbar { ToolbarItem(placement: .cancellationAction) { Button("Cancel") { store.act("toggle_switcher") } } }
        }
    }

    private var rows: [SwitcherRow] {
        _ = store.snapshot?.rev
        return store.read("switcher", as: [SwitcherRow].self) ?? []
    }
}

/// Search across every buffer and the bouncer.
struct SearchPanel: View {
    @Environment(Store.self) private var store
    @State private var query = ""

    var body: some View {
        NavigationStack {
            let v = view
            List {
                if let v {
                    if v.origin != nil {
                        Picker("Scope", selection: Binding(get: { v.scope }, set: { store.act("search_scope", ["scope": $0]) })) {
                            Text("Everywhere").tag("all")
                            // `origin` is (network, buffer).
                            Text(v.origin?.first ?? "Network").tag("network")
                            Text(v.origin?.last ?? "Here").tag("buffer")
                        }
                        .pickerStyle(.segmented)
                        .listRowSeparator(.hidden)
                    }
                    if !v.suggestions.isEmpty {
                        ScrollView(.horizontal, showsIndicators: false) {
                            HStack {
                                ForEach(v.suggestions, id: \.self) { s in
                                    Button(s) { store.act("search_complete", ["name": s]); query = view?.query ?? query }
                                        .buttonStyle(.bordered).controlSize(.small)
                                }
                            }
                        }
                        .listRowSeparator(.hidden)
                    }
                    if v.query.isEmpty {
                        Section("Filters") {
                            ForEach(v.filters, id: \.self) { f in
                                Button {
                                    store.act("search_add_filter", ["prefix": f.prefix])
                                    query = view?.query ?? query
                                } label: {
                                    HStack {
                                        Text(f.prefix).font(.callout.monospaced().weight(.semibold))
                                        Text(f.hint).font(.callout.monospaced()).foregroundStyle(Palette.mutedText)
                                        Spacer()
                                        Text(f.label).font(.caption).foregroundStyle(Palette.mutedText)
                                    }
                                }
                            }
                        }
                    }
                    ForEach(Array(v.hits.enumerated()), id: \.offset) { i, h in
                        Button { store.act("search_choose", ["index": i]) } label: {
                            VStack(alignment: .leading, spacing: 3) {
                                HStack {
                                    Text(h.nick).font(.subheadline.weight(.semibold))
                                    Text("\(h.buffer) · \(h.network)").font(.caption).foregroundStyle(Palette.mutedText)
                                    Spacer()
                                    Text(h.stamp).font(.caption2).foregroundStyle(Palette.mutedText)
                                }
                                Text(marked(h.parts)).font(.callout).lineLimit(3)
                            }
                            .opacity(h.reachable ? 1 : 0.5)
                            .foregroundStyle(Palette.text)
                        }
                        .onAppear { if i == v.hits.count - 1 && v.hasMore { store.act("search_more") } }
                    }
                    if v.busy || v.more {
                        HStack { Spacer(); ProgressView(); Spacer() }
                    } else if !v.query.isEmpty && v.hits.isEmpty {
                        Text("No messages match.").foregroundStyle(Palette.mutedText)
                    }
                }
            }
            .listStyle(.plain)
            .searchable(text: $query, placement: .navigationBarDrawer(displayMode: .always), prompt: "Search messages")
            .textInputAutocapitalization(.never)
            .autocorrectionDisabled()
            .onAppear { query = view?.query ?? "" }
            .onChange(of: query) { _, q in if q != view?.query { store.act("search_query", ["query": q]) } }
            .navigationTitle("Search")
            .navigationBarTitleDisplayMode(.inline)
            .toolbar { ToolbarItem(placement: .cancellationAction) { Button("Close") { store.act("search_close") } } }
        }
    }

    private var view: SearchView? {
        _ = store.snapshot?.rev
        return store.read("search", as: SearchView.self)
    }

    private func marked(_ parts: [SearchView.Part]) -> AttributedString {
        parts.reduce(into: AttributedString()) { out, p in
            var a = AttributedString(p.text)
            if p.matched {
                a.backgroundColor = Palette.brandSoft
                a.font = .callout.weight(.semibold)
            }
            out += a
        }
    }
}

/// Recent messages that mentioned you, from every buffer.
struct MentionsPanel: View {
    @Environment(Store.self) private var store

    var body: some View {
        NavigationStack {
            let rows = mentions
            List(rows) { m in
                Button {
                    store.act("open_mention", ["buf": m.buf.json, "time": m.time, "msgid": m.msgid.map { $0 as Any } ?? NSNull()])
                } label: {
                    VStack(alignment: .leading, spacing: 3) {
                        HStack {
                            if m.unread { Circle().fill(Palette.brand).frame(width: 7, height: 7) }
                            Text(m.nick).font(.subheadline.weight(.semibold))
                            Text(m.place).font(.caption).foregroundStyle(Palette.mutedText)
                            Spacer()
                            Text(m.when).font(.caption2).foregroundStyle(Palette.mutedText)
                        }
                        Text(m.text).font(.callout).lineLimit(3)
                    }
                    .foregroundStyle(Palette.text)
                }
            }
            .listStyle(.plain)
            .overlay {
                if rows.isEmpty { ContentUnavailableView("No mentions", systemImage: "at", description: Text("Messages that mention you show up here.")) }
            }
            .navigationTitle("Mentions")
            .navigationBarTitleDisplayMode(.inline)
            .toolbar { ToolbarItem(placement: .cancellationAction) { Button("Close") { store.act("toggle_mentions") } } }
        }
    }

    private var mentions: [MentionView] {
        _ = store.snapshot?.rev
        return store.read("mentions", as: [MentionView].self) ?? []
    }
}

/// The network's channels (`/list`), filtered and sorted.
struct ChannelBrowser: View {
    @Environment(Store.self) private var store
    @State private var query = ""

    var body: some View {
        NavigationStack {
            let v = view
            List {
                if let v {
                    ForEach(v.items) { c in
                        Button { store.act("browser_join", ["name": c.name]) } label: {
                            VStack(alignment: .leading, spacing: 2) {
                                HStack {
                                    Text(c.name).font(.callout.weight(.semibold))
                                    if c.joined { Image(systemName: "checkmark").font(.caption).foregroundStyle(Palette.ok) }
                                    Spacer()
                                    Label("\(c.users)", systemImage: "person.2").font(.caption.monospacedDigit()).foregroundStyle(Palette.mutedText)
                                }
                                if !c.topic.isEmpty { Text(c.topic).font(.caption).foregroundStyle(Palette.mutedText).lineLimit(2) }
                            }
                            .foregroundStyle(Palette.text)
                        }
                    }
                    if v.total > v.items.count {
                        Text("\(v.total - v.items.count) more — refine your search").font(.caption).foregroundStyle(Palette.mutedText)
                    }
                }
            }
            .listStyle(.plain)
            .overlay {
                if let v, v.loading && v.items.isEmpty { ProgressView("Loading channels…") }
            }
            .searchable(text: $query, placement: .navigationBarDrawer(displayMode: .always), prompt: "Filter channels")
            .onChange(of: query) { _, q in store.act("browser_query", ["query": q]) }
            .navigationTitle(v?.network ?? "Channels")
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .cancellationAction) { Button("Close") { store.act("browser_close") } }
                ToolbarItemGroup(placement: .primaryAction) {
                    if let v {
                        Menu {
                            ForEach(v.sortLabels, id: \.self) { pair in
                                Button {
                                    store.act("browser_sort", ["sort": pair[0]])
                                } label: {
                                    if pair[0] == v.sort { Label(pair[1], systemImage: "checkmark") } else { Text(pair[1]) }
                                }
                            }
                        } label: { Image(systemName: "arrow.up.arrow.down") }
                        .accessibilityLabel("Sort")
                    }
                    Button { store.act("browser_refresh") } label: { Image(systemName: "arrow.clockwise") }
                        .accessibilityLabel("Refresh")
                }
            }
        }
    }

    private var view: BrowserView? {
        _ = store.snapshot?.rev
        return store.read("browser", as: BrowserView.self)
    }
}

/// A picture full screen: pinch to zoom, double-tap to toggle, save or share.
struct ImageViewer: View {
    @Environment(Store.self) private var store
    @Environment(\.dismiss) private var dismiss
    let url: String
    @State private var scale: CGFloat = 1
    @State private var base: CGFloat = 1
    @State private var offset: CGSize = .zero
    @State private var drag: CGSize = .zero
    @State private var saved: String?

    var body: some View {
        NavigationStack {
            GeometryReader { _ in
                ZStack {
                    Color.black.ignoresSafeArea()
                    if let img = store.image(url) {
                        AnimatedImage(image: img).aspectRatio(img.size, contentMode: .fit)
                            .scaleEffect(scale)
                            .offset(x: offset.width + drag.width, y: offset.height + drag.height)
                            .gesture(MagnifyGesture().onChanged { scale = max(1, base * $0.magnification) }.onEnded { _ in base = scale })
                            .simultaneousGesture(DragGesture().onChanged { if scale > 1 { drag = $0.translation } }.onEnded { _ in
                                offset.width += drag.width
                                offset.height += drag.height
                                drag = .zero
                            })
                            .onTapGesture(count: 2) {
                                withAnimation(.snappy) {
                                    scale = scale > 1 ? 1 : 2.5
                                    base = scale
                                    if scale == 1 { offset = .zero }
                                }
                            }
                            .accessibilityLabel("Image")
                    }
                }
            }
            .toolbar {
                ToolbarItem(placement: .cancellationAction) { Button("Done") { dismiss() } }
                ToolbarItemGroup(placement: .bottomBar) {
                    Button { save() } label: { Label("Save to Photos", systemImage: "square.and.arrow.down") }
                    Spacer()
                    Button {
                        if let img = store.image(url) { UIPasteboard.general.image = img; saved = "Copied" }
                    } label: { Label("Copy", systemImage: "doc.on.doc") }
                    Spacer()
                    if let u = URL(string: url) { ShareLink(item: u) { Label("Share", systemImage: "square.and.arrow.up") } }
                }
            }
            .toolbarBackground(.visible, for: .bottomBar)
            .overlay(alignment: .top) {
                if let saved { Text(saved).padding(8).background(.thinMaterial, in: Capsule()).padding(.top, 8) }
            }
        }
    }

    private func save() {
        guard let data = store.imageData(url) else { return }
        PHPhotoLibrary.shared().performChanges {
            PHAssetCreationRequest.forAsset().addResource(with: .photo, data: data, options: nil)
        } completionHandler: { ok, _ in
            Task { @MainActor in saved = ok ? "Saved to Photos" : "Couldn't save" }
        }
    }
}
