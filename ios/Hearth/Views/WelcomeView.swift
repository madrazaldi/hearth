import SwiftUI

/// First run: pick a network, a nickname, maybe an account and channels, then
/// watch the first connection come up. The steps and their rules are the model's
/// (`hearth_model::welcome`); this view holds what is being typed.
struct WelcomeView: View {
    @Environment(Store.self) private var store
    let welcome: WelcomeData
    @State private var step = "network"
    @State private var cfg = ServerConfig()
    @State private var preset: PresetView?
    @State private var useAccount = false
    @State private var account = ""
    @State private var password = ""
    @State private var picked: Set<String> = []
    @State private var extra = ""
    @State private var nickTouched = false
    @State private var serverError: String?
    @State private var accountError: String?

    var body: some View {
        NavigationStack {
            ScrollView {
                VStack(alignment: .leading, spacing: 20) {
                    if step != "network" && step != "connect" {
                        progress
                    }
                    switch step {
                    case "server": serverStep
                    case "nick": nickStep
                    case "account": accountStep
                    case "channels": channelsStep
                    case "custom": customStep
                    case "connect": connectStep
                    default: networkStep
                    }
                }
                .padding(20)
                .frame(maxWidth: 560)
                .frame(maxWidth: .infinity)
            }
            .background(Palette.background)
            .toolbar {
                if step != "network" && !(step == "connect" && welcome.failure == nil) {
                    ToolbarItem(placement: .cancellationAction) {
                        Button("Back") { go(-1) }
                    }
                }
            }
        }
        .onAppear {
            // An attempt still running or failed: pick up where the model is. A finished one
            // (the last server deleted after onboarding) starts over.
            if welcome.step == "connect" && (welcome.saving || welcome.failure != nil) {
                step = "connect"
                cfg = welcome.server
                preset = welcome.presets.first { $0.id == welcome.preset }
            }
        }
    }

    private var flow: [String] { welcome.flow }

    private func go(_ delta: Int) {
        let i = (flow.firstIndex(of: step) ?? 0) + delta
        if i >= 0 && i < flow.count { step = flow[i] }
    }

    private var progress: some View {
        HStack(spacing: 6) {
            ForEach(flow.indices, id: \.self) { i in
                Capsule().fill(i <= (flow.firstIndex(of: step) ?? 0) ? Palette.brand : Palette.muted).frame(height: 4)
                    .accessibilityHidden(true)
            }
        }
    }

    // ── Steps ───────────────────────────────────────────────

    private var networkStep: some View {
        VStack(alignment: .leading, spacing: 16) {
            Image(systemName: "flame.fill").font(.system(size: 44)).foregroundStyle(Palette.brand)
            Text("Welcome to Hearth").font(.largeTitle.weight(.bold))
            Text("Pick a network to get started. You can add more later.").foregroundStyle(Palette.mutedText)
            ForEach(welcome.presets) { p in
                Button { choose(p) } label: {
                    HStack(spacing: 12) {
                        Image(systemName: p.kind == "bouncer" ? "server.rack" : p.kind == "custom" ? "slider.horizontal.3" : "network")
                            .font(.title3).foregroundStyle(Palette.brand).frame(width: 30)
                        VStack(alignment: .leading, spacing: 2) {
                            Text(p.label).font(.headline).foregroundStyle(Palette.text)
                            Text(p.blurb).font(.subheadline).foregroundStyle(Palette.mutedText).multilineTextAlignment(.leading)
                        }
                        Spacer()
                        Image(systemName: "chevron.right").foregroundStyle(Palette.mutedText)
                    }
                    .padding(14)
                    .background(Palette.card, in: RoundedRectangle(cornerRadius: 12))
                    .overlay(RoundedRectangle(cornerRadius: 12).stroke(Palette.muted))
                }
                .buttonStyle(.plain)
            }
        }
    }

    private var serverStep: some View {
        Card(title: "Your bouncer", subtitle: "The address of your soju bouncer.") {
            TextField("bouncer.example.com", text: $cfg.host).textInputAutocapitalization(.never).autocorrectionDisabled().keyboardType(.URL)
                .textFieldStyle(.roundedBorder)
            TextField("Port", value: $cfg.port, format: .number.grouping(.never)).keyboardType(.numberPad).textFieldStyle(.roundedBorder)
            Toggle("TLS", isOn: $cfg.tls)
            if let serverError { Text(serverError).font(.footnote).foregroundStyle(Palette.destructive) }
            Primary("Continue") {
                serverError = cfg.host.trimmingCharacters(in: .whitespaces).isEmpty ? "Enter the address of your bouncer." : portError
                if serverError == nil { go(1) }
            }
        }
    }

    private struct NickProblem: Decodable { var problem: String? }

    private var portError: String? {
        (1...65535).contains(cfg.port) ? nil : "The port is a number from 1 to 65535."
    }

    private var nickProblem: String? {
        store.read("nick_problem", ["nick": cfg.nick, "max_len": preset?.nickLen ?? 30, "network": preset?.label ?? "this network"],
                   as: NickProblem.self)?.problem
    }

    private var nickStep: some View {
        Card(title: "Choose a nickname", subtitle: "This is how people will see you on \(preset?.label ?? "the network").") {
            TextField("nickname", text: $cfg.nick).textInputAutocapitalization(.never).autocorrectionDisabled().textFieldStyle(.roundedBorder)
                .onSubmit { submitNick() }
            if nickTouched, let p = nickProblem { Text(p).font(.footnote).foregroundStyle(Palette.destructive) }
            Primary("Continue") { submitNick() }
        }
    }

    private func submitNick() {
        nickTouched = true
        if nickProblem == nil { go(1) }
    }

    private var accountStep: some View {
        Card(title: "Your account", subtitle: preset?.accountNote ?? "Log in so your nickname is yours.") {
            Toggle("I have an account", isOn: $useAccount)
            if useAccount {
                TextField("Account (defaults to your nickname)", text: $account).textInputAutocapitalization(.never).autocorrectionDisabled()
                    .textFieldStyle(.roundedBorder)
                SecureField("Password", text: $password).textFieldStyle(.roundedBorder)
            }
            if let accountError { Text(accountError).font(.footnote).foregroundStyle(Palette.destructive) }
            Primary(preset?.kind == "network" ? "Continue" : "Connect") {
                accountError = nil
                if useAccount && password.isEmpty {
                    accountError = "Enter your password, or turn off \u{201c}I have an account\u{201d}."
                    return
                }
                if preset?.kind == "network" { go(1) } else { connect(nil) }
            }
        }
    }

    private var channelsStep: some View {
        Card(title: "Pick some channels", subtitle: "Join a few to start. You can find more later.") {
            ForEach(preset?.channels ?? [], id: \.self) { ch in
                Toggle(ch, isOn: Binding(get: { picked.contains(ch) }, set: { on in if on { picked.insert(ch) } else { picked.remove(ch) } }))
            }
            TextField("Other channels, e.g. #rust #linux", text: $extra).textInputAutocapitalization(.never).autocorrectionDisabled()
                .textFieldStyle(.roundedBorder)
            Primary("Connect") { connect(nil) }
        }
    }

    @State private var customAutojoin = ""

    private var customStep: some View {
        Card(title: "Your server", subtitle: "Connect to any IRC server.") {
            TextField("Name (optional)", text: $cfg.name).textFieldStyle(.roundedBorder)
            TextField("irc.example.com", text: $cfg.host).textInputAutocapitalization(.never).autocorrectionDisabled().keyboardType(.URL)
                .textFieldStyle(.roundedBorder)
            TextField("Port", value: $cfg.port, format: .number.grouping(.never)).keyboardType(.numberPad).textFieldStyle(.roundedBorder)
            Toggle("TLS", isOn: Binding(get: { cfg.tls }, set: { cfg = switched(cfg, websocket: nil, tls: $0) }))
            Toggle("WebSocket", isOn: Binding(get: { cfg.websocket }, set: { cfg = switched(cfg, websocket: $0, tls: nil) }))
            TextField("Nickname", text: $cfg.nick).textInputAutocapitalization(.never).autocorrectionDisabled().textFieldStyle(.roundedBorder)
            Toggle("Log in to an account", isOn: $useAccount)
            if useAccount {
                TextField("Account", text: $account).textInputAutocapitalization(.never).autocorrectionDisabled().textFieldStyle(.roundedBorder)
                SecureField("Password", text: $password).textFieldStyle(.roundedBorder)
            }
            TextField("Channels to join", text: $customAutojoin).textInputAutocapitalization(.never).autocorrectionDisabled()
                .textFieldStyle(.roundedBorder)
            if let serverError { Text(serverError).font(.footnote).foregroundStyle(Palette.destructive) }
            Primary("Connect") {
                if cfg.host.trimmingCharacters(in: .whitespaces).isEmpty {
                    serverError = "A host is required."
                } else if cfg.nick.trimmingCharacters(in: .whitespaces).isEmpty {
                    serverError = "Choose a nickname."
                } else if let e = portError {
                    serverError = e
                } else {
                    serverError = nil
                    connect(customAutojoin)
                }
            }
        }
    }

    private var connectStep: some View {
        VStack(alignment: .leading, spacing: 18) {
            Text(welcome.failure == nil ? (welcome.status == "connected" ? "You're in" : "Connecting…") : "Couldn't connect")
                .font(.largeTitle.weight(.bold))
            VStack(alignment: .leading, spacing: 12) {
                ForEach(Array(welcome.stages.enumerated()), id: \.offset) { i, s in
                    HStack(spacing: 10) {
                        Group {
                            if welcome.failure != nil && i == welcome.stage {
                                Image(systemName: "xmark.circle.fill").foregroundStyle(Palette.destructive)
                            } else if i < welcome.stage || (welcome.status == "connected" && welcome.failure == nil) {
                                Image(systemName: "checkmark.circle.fill").foregroundStyle(Palette.ok)
                            } else if i == welcome.stage {
                                ProgressView().controlSize(.small)
                            } else {
                                Image(systemName: "circle").foregroundStyle(Palette.mutedText)
                            }
                        }
                        .frame(width: 22)
                        Text(s.label).foregroundStyle(i > welcome.stage ? Palette.mutedText : Palette.text)
                    }
                }
            }
            if let f = welcome.friendly {
                VStack(alignment: .leading, spacing: 6) {
                    Text(f.title).font(.headline)
                    Text(f.hint).foregroundStyle(Palette.mutedText)
                    if let raw = welcome.failure {
                        DisclosureGroup("Details") { Text(raw).font(.caption.monospaced()).textSelection(.enabled) }
                            .font(.footnote)
                    }
                }
                .padding(14)
                .background(Palette.destructive.opacity(0.1), in: RoundedRectangle(cornerRadius: 12))
                HStack {
                    Button("Change settings") {
                        store.act("welcome_edit")
                        step = store.snapshot?.welcome?.step ?? flow.first ?? "network"
                    }
                    .buttonStyle(.bordered)
                    // The model's copy has the channels the first attempt parsed, and the saved id.
                    Primary("Try again") { store.act("welcome_connect", ["server": welcome.server.json]) }
                }
            }
            if let note = welcome.nickNote {
                Text(note).font(.callout).foregroundStyle(Palette.mutedText)
            }
            if welcome.status == "connected" && welcome.failure == nil && welcome.saslFailed {
                Label("Your account login failed, so you're connected without it. Check the password in Settings.", systemImage: "exclamationmark.triangle")
                    .font(.callout)
                    .foregroundStyle(Palette.warn)
            }
            if welcome.status == "connected" && welcome.failure == nil {
                Primary("Start chatting") { store.act("welcome_done") }
            }
        }
    }

    // ── Actions ─────────────────────────────────────────────

    private func choose(_ p: PresetView) {
        store.act("welcome_choose", ["preset": p.id])
        let keepNick = cfg.nick
        cfg = store.snapshot?.welcome?.server ?? ServerConfig()
        if cfg.nick.isEmpty { cfg.nick = keepNick }
        preset = p
        useAccount = p.kind == "bouncer"
        picked = Set(p.channels)
        extra = ""
        nickTouched = false
        serverError = nil
        accountError = nil
        step = store.snapshot?.welcome?.flow.dropFirst().first ?? "nick"
    }

    private func connect(_ channels: String?) {
        var c = cfg
        c.nick = c.nick.trimmingCharacters(in: .whitespaces)
        c.sasl = useAccount ? "plain" : "none"
        c.saslUsername = useAccount ? (account.trimmingCharacters(in: .whitespaces).isEmpty ? c.nick : account.trimmingCharacters(in: .whitespaces)) : ""
        c.saslPassword = useAccount ? password : ""
        var args: [String: Any] = ["server": c.json]
        if let channels {
            args["channels"] = channels
        } else if preset?.kind == "network" {
            args["channels"] = (preset?.channels.filter { picked.contains($0) } ?? []).joined(separator: " ") + " " + extra
        }
        if let e = store.act("welcome_connect", args)["error"] as? String {
            serverError = e
            return
        }
        cfg = c
        step = "connect"
    }
}

private struct Card<Content: View>: View {
    let title: String
    let subtitle: String
    @ViewBuilder let content: Content

    var body: some View {
        VStack(alignment: .leading, spacing: 14) {
            Text(title).font(.title.weight(.bold))
            Text(subtitle).foregroundStyle(Palette.mutedText)
            content
        }
    }
}

private struct Primary: View {
    let title: String
    let action: () -> Void

    init(_ title: String, action: @escaping () -> Void) {
        self.title = title
        self.action = action
    }

    var body: some View {
        Button(action: action) {
            Text(title).font(.headline).frame(maxWidth: .infinity).padding(.vertical, 6)
        }
        .buttonStyle(.borderedProminent)
    }
}
