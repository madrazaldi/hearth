import SwiftUI

/// The settings pages, as on the desktop: servers, general, appearance, notifications, aliases, privacy.
struct SettingsView: View {
    @Environment(Store.self) private var store
    let snap: Snapshot
    @State private var path: [Page] = []

    enum Page: Hashable {
        case tab(String)
        case server(String)
    }

    static let tabs: [(String, String, String)] = [
        ("servers", "Servers", "server.rack"),
        ("general", "General", "gearshape"),
        ("appearance", "Appearance", "moon"),
        ("notifications", "Notifications", "bell"),
        ("aliases", "Aliases", "terminal"),
        ("privacy", "Privacy & data", "lock"),
    ]

    var body: some View {
        NavigationStack(path: $path) {
            List(Self.tabs, id: \.0) { t in
                NavigationLink(value: Page.tab(t.0)) { Label(t.1, systemImage: t.2) }
            }
            .navigationTitle("Settings")
            .navigationBarTitleDisplayMode(.inline)
            .toolbar { ToolbarItem(placement: .confirmationAction) { Button("Done") { store.act("close_settings") } } }
            .navigationDestination(for: Page.self) { page in
                switch page {
                case .tab("servers"): ServersPage(path: $path)
                case .tab("general"): GeneralPage()
                case .tab("appearance"): AppearancePage()
                case .tab("notifications"): NotificationsPage()
                case .tab("aliases"): AliasesPage()
                case .tab("privacy"): PrivacyPage()
                case .tab: EmptyView()
                case .server(let id): ServerFormPage(serverID: id, path: $path)
                }
            }
        }
        .onAppear {
            guard let open = snap.settingsOpen, Self.tabs.contains(where: { $0.0 == open.tab }) else { return }
            path = [.tab(open.tab)]
            if open.tab == "servers", let s = open.serverId { path.append(.server(s)) }
        }
    }
}

/// Writes one settings key back to the model.
@MainActor
func setSetting(_ key: String, _ value: Any) {
    Store.shared.act("update_settings", ["patch": [key: value]])
}

/// A toggle bound to a settings key.
struct SettingToggle: View {
    let title: String
    let key: String
    let value: Bool
    var note: String?

    var body: some View {
        Toggle(isOn: Binding(get: { value }, set: { setSetting(key, $0) })) {
            VStack(alignment: .leading, spacing: 2) {
                Text(title)
                if let note { Text(note).font(.caption).foregroundStyle(Palette.mutedText) }
            }
        }
    }
}

private struct GeneralPage: View {
    @Environment(Store.self) private var store

    var body: some View {
        let s = store.snapshot?.settings ?? Settings()
        Form {
            Section {
                Stepper(value: Binding(get: { s.autoAwayMinutes }, set: { setSetting("autoAwayMinutes", $0) }), in: 0...240, step: 5) {
                    LabeledContent("Mark me away after", value: s.autoAwayMinutes == 0 ? "Never" : "\(s.autoAwayMinutes) min")
                }
            } footer: {
                Text("While Hearth is in the background.")
            }
            Section("Typing") {
                SettingToggle(title: "Let others see when I'm typing", key: "sendTyping", value: s.sendTyping)
                SettingToggle(title: "Show when others are typing", key: "showTyping", value: s.showTyping)
            }
        }
        .navigationTitle("General")
        .navigationBarTitleDisplayMode(.inline)
    }
}

private struct AppearancePage: View {
    @Environment(Store.self) private var store

    var body: some View {
        let s = store.snapshot?.settings ?? Settings()
        Form {
            Picker("Theme", selection: Binding(get: { s.theme }, set: { setSetting("theme", $0) })) {
                Text("System").tag("system")
                Text("Light").tag("light")
                Text("Dark").tag("dark")
            }
            Picker("Layout", selection: Binding(get: { s.layout }, set: { setSetting("layout", $0) })) {
                Text("Modern").tag("cozy")
                Text("Compact").tag("compact")
                Text("Columns").tag("columns")
            }
            Stepper(value: Binding(get: { s.fontSize }, set: { setSetting("fontSize", $0) }), in: 11...22) {
                LabeledContent("Text size", value: "\(s.fontSize)")
            }
            Section("Time") {
                Picker("Clock", selection: Binding(get: { s.clock }, set: { setSetting("clock", $0) })) {
                    Text("24-hour").tag("24h")
                    Text("12-hour").tag("12h")
                }
                SettingToggle(title: "Show seconds", key: "showSeconds", value: s.showSeconds)
            }
            Section("Messages") {
                Picker("Joins and parts", selection: Binding(get: { s.membership }, set: { setSetting("membership", $0) })) {
                    Text("Show").tag("show")
                    Text("Collapse").tag("collapse")
                    Text("Hide").tag("hide")
                }
                SettingToggle(title: "Colour nicknames", key: "nickColors", value: s.nickColors)
            }
        }
        .navigationTitle("Appearance")
        .navigationBarTitleDisplayMode(.inline)
    }
}

private struct NotificationsPage: View {
    @Environment(Store.self) private var store
    @State private var words = ""
    @State private var ignore = ""

    var body: some View {
        let s = store.snapshot?.settings ?? Settings()
        Form {
            Section {
                SettingToggle(title: "Mentions and highlight words", key: "notifyHighlights", value: s.notifyHighlights)
                SettingToggle(title: "Private messages", key: "notifyPrivate", value: s.notifyPrivate)
            } header: {
                Text("Notify me about")
            } footer: {
                Text("Each buffer's menu can override this: all messages, mentions only, or muted.")
            }
            Section {
                TextField("word, another, /regex/i", text: $words)
                    .textInputAutocapitalization(.never)
                    .autocorrectionDisabled()
                    .onSubmit { save() }
                Button("Save highlight words", action: save)
            } header: {
                Text("Highlight words")
            } footer: {
                Text("Comma-separated. Your nickname always highlights.")
            }
            Section("Per server") {
                ForEach(store.snapshot?.servers ?? []) { row in
                    NavigationLink(row.config.name.isEmpty ? row.config.host : row.config.name) {
                        HighlightsPage(server: row.config)
                    }
                }
            }
            Section {
                ForEach(s.ignores, id: \.self) { m in
                    Text(m).font(.callout.monospaced())
                        .swipeActions { Button("Remove", role: .destructive) { store.act("ignore", ["mask": m, "on": false]) } }
                }
                HStack {
                    TextField("nick or nick!user@host", text: $ignore)
                        .textInputAutocapitalization(.never)
                        .autocorrectionDisabled()
                    Button("Add") {
                        store.act("ignore", ["mask": ignore, "on": true])
                        ignore = ""
                    }
                    .disabled(ignore.trimmingCharacters(in: .whitespaces).isEmpty)
                }
            } header: {
                Text("Ignored")
            } footer: {
                Text("* and ? are wildcards.")
            }
        }
        .navigationTitle("Notifications")
        .navigationBarTitleDisplayMode(.inline)
        .onAppear { words = s.highlightWords.joined(separator: ", ") }
    }

    private func save() {
        let list = words.split(separator: ",").map { $0.trimmingCharacters(in: .whitespaces) }.filter { !$0.isEmpty }
        setSetting("highlightWords", list)
    }
}

/// A server's own highlight rules and "never highlight" list, with a live tester.
private struct HighlightsPage: View {
    @Environment(Store.self) private var store
    let server: ServerConfig
    @State private var words = ""
    @State private var never = ""
    @State private var sample = ""
    @State private var from = ""

    private struct Test: Decodable {
        struct Result: Decodable {
            var hit: Bool
            var why: String
        }
        var errors: [String]
        var test: Result?
    }

    var body: some View {
        let t = store.read("highlight_test", ["server": server.id, "words": words, "never": never, "sample": sample, "sample_from": from], as: Test.self)
        Form {
            Section {
                TextEditor(text: $words).font(.callout.monospaced()).frame(minHeight: 100)
                    .textInputAutocapitalization(.never).autocorrectionDisabled()
                ForEach(t?.errors ?? [], id: \.self) { Text($0).font(.caption).foregroundStyle(Palette.destructive) }
            } header: {
                Text("Highlight rules")
            } footer: {
                Text("One word or /regex/flags per line.")
            }
            Section("Never highlight") {
                TextField("bots, relays, masks", text: $never).textInputAutocapitalization(.never).autocorrectionDisabled()
            }
            Section("Test") {
                TextField("From (nick)", text: $from).textInputAutocapitalization(.never).autocorrectionDisabled()
                TextField("A message", text: $sample)
                if let r = t?.test {
                    Label(r.why, systemImage: r.hit ? "checkmark.circle.fill" : "xmark.circle").foregroundStyle(r.hit ? Palette.ok : Palette.mutedText)
                }
            }
            Button("Save") {
                store.act("highlights_save", ["server": server.id, "words": words, "never": never])
            }
            .disabled(!(t?.errors.isEmpty ?? true))
        }
        .navigationTitle(server.name.isEmpty ? server.host : server.name)
        .navigationBarTitleDisplayMode(.inline)
        .onAppear {
            let f = store.act("highlights", ["server": server.id])
            words = f["words"] as? String ?? ""
            never = f["never"] as? String ?? ""
        }
    }
}

private struct AliasesPage: View {
    @Environment(Store.self) private var store
    @State private var name = ""
    @State private var bodyText = ""
    @State private var error: String?

    var body: some View {
        let aliases = (store.snapshot?.settings.aliases ?? [:]).sorted { $0.key.localizedCaseInsensitiveCompare($1.key) == .orderedAscending }
        Form {
            Section {
                ForEach(aliases, id: \.key) { a in
                    Button {
                        name = a.key
                        bodyText = a.value
                    } label: {
                        VStack(alignment: .leading, spacing: 2) {
                            Text("/" + a.key).font(.callout.monospaced().weight(.semibold)).foregroundStyle(Palette.text)
                            Text(a.value).font(.caption.monospaced()).foregroundStyle(Palette.mutedText).lineLimit(2)
                        }
                    }
                    .swipeActions { Button("Remove", role: .destructive) { store.act("alias_remove", ["name": a.key]) } }
                }
            } footer: {
                Text("For example /ns → /msg NickServ $*. Use $1…$9, $2-, $*, $nick, $channel and $network; separate commands with ;.")
            }
            Section(aliases.contains { $0.key == name } ? "Edit alias" : "New alias") {
                TextField("name", text: $name).textInputAutocapitalization(.never).autocorrectionDisabled()
                TextField("/command $*", text: $bodyText, axis: .vertical).font(.callout.monospaced())
                    .textInputAutocapitalization(.never).autocorrectionDisabled()
                if let error { Text(error).font(.caption).foregroundStyle(Palette.destructive) }
                Button("Save") {
                    let r = store.act("alias_save", ["name": name, "body": bodyText])
                    if r["ok"] as? Bool == true {
                        name = ""
                        bodyText = ""
                        error = nil
                    } else {
                        error = r["error"] as? String
                    }
                }
            }
        }
        .navigationTitle("Aliases")
        .navigationBarTitleDisplayMode(.inline)
    }
}

private struct PrivacyPage: View {
    @Environment(Store.self) private var store
    @State private var confirm = false

    var body: some View {
        let s = store.snapshot?.settings ?? Settings()
        Form {
            Section {
                SettingToggle(title: "Keep messages on this device", key: "storeLogs", value: s.storeLogs,
                              note: "Scrollback that survives restarts, and search on servers without history.")
                Picker("Delete messages older than", selection: Binding(get: { s.logRetentionDays }, set: { setSetting("logRetentionDays", $0) })) {
                    Text("Never").tag(0)
                    Text("30 days").tag(30)
                    Text("90 days").tag(90)
                    Text("1 year").tag(365)
                }
                Button("Delete saved messages…", role: .destructive) { confirm = true }
            } header: {
                Text("Saved scrollback")
            }
            Section {
                SettingToggle(title: "Link previews", key: "linkPreviews", value: s.linkPreviews,
                              note: "Hearth fetches pages and images itself, and never from local or private addresses.")
                SettingToggle(title: "Show image links as images", key: "inlineImages", value: s.inlineImages)
                SettingToggle(title: "Play animations", key: "autoplayAnimations", value: s.autoplayAnimations)
                SettingToggle(title: "Profile pictures", key: "loadAvatars", value: s.loadAvatars)
            } header: {
                Text("Fetched for you")
            }
        }
        .navigationTitle("Privacy & data")
        .navigationBarTitleDisplayMode(.inline)
        .confirmationDialog("Delete every saved message on this device?", isPresented: $confirm, titleVisibility: .visible) {
            Button("Delete", role: .destructive) { store.act("clear_logs") }
        }
    }
}

private struct ServersPage: View {
    @Environment(Store.self) private var store
    @Binding var path: [SettingsView.Page]

    var body: some View {
        List {
            ForEach(store.snapshot?.servers ?? []) { row in
                NavigationLink(value: SettingsView.Page.server(row.id)) {
                    HStack {
                        Circle().fill(Palette.state(row.status ?? "disconnected")).frame(width: 8, height: 8)
                        VStack(alignment: .leading) {
                            Text(row.config.name.isEmpty ? row.config.host : row.config.name)
                            Text("\(row.config.host):\(row.config.port)\(row.isBouncer ? " · bouncer" : "")").font(.caption).foregroundStyle(Palette.mutedText)
                        }
                    }
                }
            }
            Button { path.append(.server("new")) } label: { Label("Add a server", systemImage: "plus") }
        }
        .navigationTitle("Servers")
        .navigationBarTitleDisplayMode(.inline)
    }
}

/// Add or edit a server. Validation and saving are the model's (`ServerForm`).
struct ServerFormPage: View {
    @Environment(Store.self) private var store
    let serverID: String
    @Binding var path: [SettingsView.Page]
    @State private var s = ServerConfig()
    @State private var autojoin = ""
    @State private var perform = ""
    @State private var error: String?
    @State private var loaded = false
    @State private var confirmDelete = false
    @State private var editingNetwork: NetworkDraft?

    private var isNew: Bool { serverID == "new" }
    private var row: ServerRow? { store.snapshot?.servers.first { $0.id == serverID } }

    var body: some View {
        Form {
            if let error {
                Text(error).foregroundStyle(Palette.destructive)
            }
            Section("Server") {
                TextField("Name", text: $s.name)
                TextField("Host", text: $s.host).textInputAutocapitalization(.never).autocorrectionDisabled().keyboardType(.URL)
                TextField("Port", value: $s.port, format: .number.grouping(.never)).keyboardType(.numberPad)
                Toggle("TLS", isOn: Binding(get: { s.tls }, set: { setTLS($0) }))
                Toggle("WebSocket", isOn: Binding(get: { s.websocket }, set: { setTransport($0) }))
                if s.websocket {
                    TextField("WebSocket path", text: $s.websocketPath).textInputAutocapitalization(.never).autocorrectionDisabled()
                }
            }
            Section("You") {
                TextField("Nickname", text: $s.nick).textInputAutocapitalization(.never).autocorrectionDisabled()
                TextField("Username (optional)", text: $s.username).textInputAutocapitalization(.never).autocorrectionDisabled()
                TextField("Real name (optional)", text: $s.realname)
            }
            Section {
                Picker("Log in with", selection: $s.sasl) {
                    Text("Nothing").tag("none")
                    Text("Account and password").tag("plain")
                    Text("Client certificate").tag("external")
                }
                if s.sasl == "plain" {
                    TextField("Account", text: $s.saslUsername).textInputAutocapitalization(.never).autocorrectionDisabled()
                    SecureField("Password", text: $s.saslPassword)
                }
                if s.sasl == "external" {
                    if s.clientCert.isEmpty {
                        Button("Generate a certificate") { generateCert() }
                    } else {
                        LabeledContent("Certificate") { Text(URL(fileURLWithPath: s.clientCert).lastPathComponent).font(.caption.monospaced()) }
                    }
                }
                if s.sasl != "none" { Toggle("Require login", isOn: $s.saslRequired) }
                SecureField("Server password (optional)", text: $s.password)
            } header: {
                Text("Account")
            } footer: {
                Text("Passwords are kept in the keychain.")
            }
            Section {
                TextField("#channel, #another", text: $autojoin).textInputAutocapitalization(.never).autocorrectionDisabled()
                Toggle("Connect on launch", isOn: $s.autoconnect)
            } header: {
                Text("Channels")
            }
            Section("Advanced") {
                Toggle("Allow invalid certificates", isOn: $s.acceptInvalidCerts)
                TextField("Pinned certificate SHA-256", text: $s.pinnedCertSha256).font(.caption.monospaced())
                    .textInputAutocapitalization(.never).autocorrectionDisabled()
                TextField("Fallback encoding (e.g. windows-1252)", text: $s.fallbackEncoding).textInputAutocapitalization(.never).autocorrectionDisabled()
                Picker("Proxy", selection: $s.proxy.kind) {
                    Text("None").tag("none")
                    Text("SOCKS5").tag("socks5")
                    Text("HTTP CONNECT").tag("http")
                }
                if s.proxy.kind != "none" {
                    TextField("Proxy host", text: $s.proxy.host).textInputAutocapitalization(.never).autocorrectionDisabled()
                    TextField("Proxy port", value: $s.proxy.port, format: .number.grouping(.never)).keyboardType(.numberPad)
                    TextField("Proxy username", text: $s.proxy.username).textInputAutocapitalization(.never).autocorrectionDisabled()
                    SecureField("Proxy password", text: $s.proxy.password)
                }
                VStack(alignment: .leading) {
                    Text("Commands on connect").font(.caption).foregroundStyle(Palette.mutedText)
                    TextEditor(text: $perform).font(.callout.monospaced()).frame(minHeight: 70)
                        .textInputAutocapitalization(.never).autocorrectionDisabled()
                }
            }
            if let row, row.isBouncer, let conn = row.conn {
                Section("Bouncer networks") {
                    ForEach(row.networks) { n in
                        Button { editingNetwork = NetworkDraft(conn: conn, n) } label: {
                            HStack {
                                Circle().fill(Palette.state(n.state)).frame(width: 8, height: 8)
                                VStack(alignment: .leading) {
                                    Text(n.name).foregroundStyle(Palette.text)
                                    Text(n.error ?? "\(n.host):\(n.port)").font(.caption).foregroundStyle(Palette.mutedText)
                                }
                            }
                        }
                        .swipeActions { Button("Delete", role: .destructive) { store.act("bouncer_delete", ["conn": conn, "netid": n.id]) } }
                    }
                    Button { editingNetwork = NetworkDraft(conn: conn) } label: { Label("Add a network", systemImage: "plus") }
                }
            }
            if !isNew, let row {
                Section {
                    if let conn = row.conn, row.status == "connected" || row.status == "connecting" {
                        Button("Disconnect") { store.act("disconnect", ["server": conn]) }
                    } else {
                        Button("Connect") { store.act("connect", ["server": row.id]) }
                    }
                    Button("Delete server", role: .destructive) { confirmDelete = true }
                }
            }
        }
        .navigationTitle(isNew ? "Add a server" : "Edit \(s.name.isEmpty ? s.host : s.name)")
        .navigationBarTitleDisplayMode(.inline)
        .toolbar { ToolbarItem(placement: .confirmationAction) { Button(isNew ? "Connect" : "Save", action: save) } }
        .confirmationDialog("Delete this server?", isPresented: $confirmDelete, titleVisibility: .visible) {
            Button("Delete", role: .destructive) {
                store.act("delete_server", ["id": serverID])
                path.removeLast()
            }
        }
        .sheet(item: $editingNetwork) { d in NetworkForm(draft: d) }
        .onAppear(perform: load)
    }

    private func load() {
        guard !loaded else { return }
        loaded = true
        if let row {
            s = row.config
        } else if let draft = store.read("take_server_draft", as: ServerDraft.self)?.server {
            s = draft
        }
        autojoin = s.autojoin.joined(separator: ", ")
        perform = s.perform.joined(separator: "\n")
    }

    private func setTransport(_ ws: Bool) { s = switched(s, websocket: ws, tls: nil) }

    private func setTLS(_ tls: Bool) { s = switched(s, websocket: nil, tls: tls) }

    private func save() {
        let r = store.act("submit_server", ["server": s.json, "autojoin": autojoin, "perform": perform, "connect": isNew])
        if let e = r["error"] as? String {
            error = e
        } else {
            error = nil
            path.removeLast()
        }
    }

    private func generateCert() {
        let name = s.name.isEmpty ? (s.host.isEmpty ? "hearth" : s.host) : s.name
        guard let req = store.act("generate_cert", ["server": name])["req"] else { return }
        Task {
            for _ in 0..<30 {
                let r = store.act("take_result", ["req": req])
                if let ok = r["ok"] as? [String: Any] {
                    s.clientCert = ok["path"] as? String ?? ""
                    return
                }
                if let e = r["error"] as? String {
                    error = e
                    return
                }
                try? await Task.sleep(for: .milliseconds(100))
            }
        }
    }
}

/// A soju network being added or edited.
struct NetworkDraft: Identifiable {
    var conn: String
    var netid: String?
    var name = ""
    var host = ""
    var port = "6697"
    var tls = true
    var nickname = ""
    var username = ""
    var pass = ""
    var id: String { netid ?? "new" }

    init(conn: String) {
        self.conn = conn
    }

    init(conn: String, _ n: BouncerNetwork) {
        self.conn = conn
        netid = n.id
        name = n.name
        host = n.host
        port = n.port
        tls = n.tls
        nickname = n.nickname
        username = n.username
    }
}

private struct NetworkForm: View {
    @Environment(Store.self) private var store
    @Environment(\.dismiss) private var dismiss
    @State var draft: NetworkDraft

    var body: some View {
        NavigationStack {
            Form {
                TextField("Name", text: $draft.name)
                TextField("Host", text: $draft.host).textInputAutocapitalization(.never).autocorrectionDisabled()
                TextField("Port", text: $draft.port).keyboardType(.numberPad)
                Toggle("TLS", isOn: $draft.tls)
                TextField("Nickname", text: $draft.nickname).textInputAutocapitalization(.never).autocorrectionDisabled()
                TextField("Username", text: $draft.username).textInputAutocapitalization(.never).autocorrectionDisabled()
                SecureField("Password", text: $draft.pass)
            }
            .navigationTitle(draft.netid == nil ? "Add a network" : "Edit \(draft.name)")
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .cancellationAction) { Button("Cancel") { dismiss() } }
                ToolbarItem(placement: .confirmationAction) {
                    Button("Save") {
                        let r = store.act("bouncer_save", [
                            "conn": draft.conn, "netid": draft.netid.map { $0 as Any } ?? NSNull(), "name": draft.name, "host": draft.host,
                            "port": draft.port, "tls": draft.tls, "nickname": draft.nickname, "username": draft.username, "pass": draft.pass,
                        ])
                        if r["ok"] as? Bool == true { dismiss() }
                    }
                }
            }
        }
    }
}

/// Flip the server form's transport or TLS; the model moves the port off the other default.
@MainActor
func switched(_ s: ServerConfig, websocket: Bool?, tls: Bool?) -> ServerConfig {
    var args: [String: Any] = ["server": s.json]
    args["websocket"] = websocket.map { $0 as Any } ?? NSNull()
    args["tls"] = tls.map { $0 as Any } ?? NSNull()
    return Store.shared.read("server_form_switch", args, as: ServerConfig.self) ?? s
}

private struct ServerDraft: Decodable {
    var server: ServerConfig?
}
