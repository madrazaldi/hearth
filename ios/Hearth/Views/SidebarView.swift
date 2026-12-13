import SwiftUI

struct SidebarView: View {
    @Environment(Store.self) private var store
    let snap: Snapshot
    @Binding var selection: BufID?

    var body: some View {
        List(selection: $selection) {
            ForEach(snap.networks) { n in
                if n.isControl {
                    // A bouncer's own entry is a label over its networks.
                    Section {
                        NetworkRow(network: n).tag(n.serverBuffer)
                    } header: {
                        Text(n.name.uppercased()).font(.caption2.weight(.semibold)).foregroundStyle(Palette.mutedText)
                    }
                } else {
                    Section(isExpanded: Binding(get: { !n.collapsed }, set: { _ in store.act("toggle_network", ["conn": n.id]) })) {
                        ForEach(n.buffers) { b in
                            BufferRowView(row: b).tag(b.id)
                        }
                    } header: {
                        NetworkHeader(network: n, selection: $selection)
                    }
                }
            }
        }
        .listStyle(.sidebar)
        // On iPad the column is too narrow for the title beside its buttons.
        .navigationTitle(UIDevice.current.userInterfaceIdiom == .pad ? "" : "Hearth")
        .toolbar {
            ToolbarItemGroup(placement: .topBarTrailing) {
                Button { store.act("toggle_mentions") } label: { Image(systemName: "at") }
                    .accessibilityLabel("Mentions")
                    .overlay(alignment: .topTrailing) {
                        if snap.attention > 0 { Circle().fill(Palette.brand).frame(width: 8, height: 8).offset(x: 4, y: -2) }
                    }
                Button { store.act("search_open") } label: { Image(systemName: "magnifyingglass") }
                    .accessibilityLabel("Search messages")
                    .disabled(!snap.canSearch)
                Menu {
                    Button { store.act("toggle_switcher") } label: { Label("Jump to…", systemImage: "arrow.right.circle") }
                    Button { store.act("browse_channels", [:]) } label: { Label("Browse channels", systemImage: "number") }
                        .disabled(snap.active == nil)
                    Button { store.act("open_settings", ["tab": "servers", "server": "new"]) } label: { Label("Add network", systemImage: "plus") }
                    Divider()
                    Button { store.act("mark_all_read") } label: { Label("Mark everything read", systemImage: "checkmark.circle") }
                    Button { store.act("open_settings", ["tab": "appearance"]) } label: { Label("Settings", systemImage: "gearshape") }
                } label: {
                    Image(systemName: "ellipsis.circle")
                }
                .accessibilityLabel("More")
            }
        }
        .safeAreaInset(edge: .bottom) {
            if let f = snap.footer { Footer(footer: f) }
        }
        .overlay {
            if snap.networks.isEmpty {
                ContentUnavailableView {
                    Label("No networks", systemImage: "network")
                } actions: {
                    Button("Add a network") { store.act("open_settings", ["tab": "servers", "server": "new"]) }
                }
            }
        }
    }
}

private struct NetworkHeader: View {
    @Environment(Store.self) private var store
    let network: NetworkView
    @Binding var selection: BufID?

    var body: some View {
        HStack(spacing: 8) {
            Circle().fill(Palette.state(network.state)).frame(width: 7, height: 7)
            Text(network.name).font(.subheadline.weight(.semibold)).foregroundStyle(Palette.text).textCase(nil)
            if !network.statusLabel.isEmpty {
                Text(network.statusLabel).font(.caption).foregroundStyle(Palette.mutedText).textCase(nil)
            }
            Spacer()
            if network.collapsed && network.hiddenHighlights > 0 {
                Badge(count: network.hiddenHighlights, mention: true)
            }
        }
        .contentShape(Rectangle())
        .onTapGesture { selection = network.serverBuffer }
        .contextMenu {
            Button { selection = network.serverBuffer } label: { Label("Open server buffer", systemImage: "server.rack") }
            Button { store.act("mark_network_read", ["conn": network.id]) } label: { Label("Mark network read", systemImage: "checkmark") }
            Button { store.act("browse_channels", ["conn": network.id]) } label: { Label("Browse channels", systemImage: "number") }
            Button { store.act("reconnect", ["server": network.id]) } label: { Label("Reconnect", systemImage: "arrow.clockwise") }
        }
        .accessibilityAddTraits(.isButton)
        .accessibilityLabel("\(network.name), \(network.state)")
    }
}

/// A bouncer's control connection: one row that opens its server buffer.
private struct NetworkRow: View {
    let network: NetworkView

    var body: some View {
        HStack {
            Image(systemName: "server.rack").foregroundStyle(Palette.mutedText)
            Text(network.name)
            Spacer()
            Circle().fill(Palette.state(network.state)).frame(width: 7, height: 7)
        }
    }
}

struct BufferRowView: View {
    @Environment(Store.self) private var store
    let row: BufferRow

    var body: some View {
        HStack(spacing: 10) {
            icon.frame(width: 22)
            Text(row.name)
                .lineLimit(1)
                .fontWeight(row.unread > 0 && !row.muted ? .semibold : .regular)
                .foregroundStyle(row.joined || row.kind != "channel" ? Palette.text : Palette.mutedText)
            if row.typing {
                Image(systemName: "ellipsis.bubble").font(.caption).foregroundStyle(Palette.mutedText).accessibilityLabel("typing")
            }
            if row.draft {
                Image(systemName: "pencil").font(.caption).foregroundStyle(Palette.mutedText).accessibilityLabel("draft")
            }
            Spacer(minLength: 4)
            if row.pinned {
                Image(systemName: "pin.fill").font(.caption2).foregroundStyle(Palette.mutedText)
            }
            if row.muted {
                Image(systemName: "bell.slash").font(.caption2).foregroundStyle(Palette.mutedText)
            }
            if row.highlights > 0 {
                Badge(count: row.highlights, mention: true)
            } else if row.unread > 0 && !row.muted {
                Badge(count: row.unread)
            }
        }
        .accessibilityElement(children: .ignore)
        .accessibilityLabel(row.label)
        .contextMenu { BufferMenu(id: row.id, kind: row.kind, joined: row.joined, pinned: row.pinned, level: row.level) }
    }

    @ViewBuilder private var icon: some View {
        switch row.kind {
        case "query":
            ZStack(alignment: .bottomTrailing) {
                Avatar(name: row.name, url: row.avatar, size: 20)
                if let online = row.online {
                    Circle().fill(online ? Palette.ok : Palette.mutedText).frame(width: 7, height: 7)
                        .overlay(Circle().stroke(Palette.sidebar, lineWidth: 1.5))
                }
            }
        case "server":
            Image(systemName: "server.rack").foregroundStyle(Palette.mutedText)
        default:
            Image(systemName: "number").foregroundStyle(Palette.mutedText)
        }
    }
}

/// What a buffer's menu offers (the sidebar and the chat header share it).
struct BufferMenu: View {
    @Environment(Store.self) private var store
    let id: BufID
    let kind: String
    let joined: Bool
    let pinned: Bool
    let level: String?

    var body: some View {
        if kind != "server" {
            Button { store.act("set_pinned", ["id": id.json, "pinned": !pinned]) } label: {
                Label(pinned ? "Unpin" : "Pin", systemImage: pinned ? "pin.slash" : "pin")
            }
        }
        Button { store.act("mark_read", ["id": id.json]) } label: { Label("Mark read", systemImage: "checkmark") }
        Button { store.act("mark_unread", ["id": id.json]) } label: { Label("Mark unread", systemImage: "circle.fill") }
        Button { store.act("mark_network_read", ["conn": id.conn]) } label: { Label("Mark network read", systemImage: "checkmark.circle") }
        Menu {
            ForEach([(nil, "Default"), ("all", "All messages"), ("mentions", "Mentions only"), ("none", "Nothing (mute)")], id: \.1) { lvl, label in
                Button {
                    store.act("set_notify", ["id": id.json, "level": lvl.map { $0 as Any } ?? NSNull()])
                } label: {
                    if level == lvl { Label(label, systemImage: "checkmark") } else { Text(label) }
                }
            }
        } label: {
            Label("Notifications", systemImage: "bell")
        }
        if kind == "channel" && !joined {
            Button { store.act("rejoin", ["id": id.json]) } label: { Label("Rejoin", systemImage: "arrow.uturn.right") }
        }
        if kind != "server" {
            Divider()
            Button(role: .destructive) { store.act("close_buffer", ["id": id.json]) } label: {
                Label(kind == "channel" && joined ? "Leave" : "Close", systemImage: "xmark")
            }
        }
    }
}

private struct Footer: View {
    @Environment(Store.self) private var store
    let footer: FooterView

    var body: some View {
        HStack(spacing: 10) {
            ZStack(alignment: .bottomTrailing) {
                Avatar(name: footer.nick, url: nil, size: 30)
                Circle().fill(footer.away ? Palette.warn : Palette.state(footer.state)).frame(width: 9, height: 9)
                    .overlay(Circle().stroke(Palette.sidebar, lineWidth: 2))
            }
            VStack(alignment: .leading, spacing: 1) {
                Text(footer.nick).font(.subheadline.weight(.semibold))
                Text(footer.statusText).font(.caption).foregroundStyle(Palette.mutedText)
            }
            Spacer()
            Menu {
                if footer.away {
                    Button("Back") { runOnConn("/back") }
                } else {
                    Button("Set away") { runOnConn("/away Away") }
                }
            } label: {
                Image(systemName: "chevron.up.chevron.down").foregroundStyle(Palette.mutedText)
            }
            .accessibilityLabel("Presence")
        }
        .padding(.horizontal, 16)
        .padding(.vertical, 10)
        .background(.bar)
    }

    private func runOnConn(_ line: String) {
        if store.snapshot?.active?.conn != footer.conn {
            store.act("open_buffer", ["id": BufID(conn: footer.conn, key: "").json])
        }
        store.act("run", ["line": line])
    }
}
