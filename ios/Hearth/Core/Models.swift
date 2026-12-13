import Foundation

// What the Rust side's reads return (crates/hearth-ffi/src/views.rs), field for field.

struct BufID: Codable, Hashable {
    var conn: String
    var key: String

    var json: [String: Any] { ["conn": conn, "key": key] }
    var isServer: Bool { key.isEmpty }
}

struct Snapshot: Decodable {
    var rev: UInt64
    var mock: Bool
    var ready: Bool
    var welcoming: Bool
    var welcome: WelcomeData?
    var networks: [NetworkView]
    var footer: FooterView?
    var active: BufID?
    var header: HeaderView?
    var notice: NoticeView?
    var composer: ComposerView?
    var toasts: [ToastView]
    var settings: Settings
    var servers: [ServerRow]
    var settingsOpen: SettingsOpen?
    var switcherOpen: Bool
    var searchOpen: Bool
    var mentionsOpen: Bool
    var channelInfoOpen: Bool
    var browserOpen: Bool
    var canSearch: Bool
    var attention: UInt32
    var title: String
    var serverDraft: ServerConfig?
    var outbox: [OsEffect]
}

struct SettingsOpen: Decodable, Equatable {
    var tab: String
    var serverId: String?
}

struct NetworkView: Decodable, Identifiable {
    var id: String
    var name: String
    var state: String
    var statusLabel: String
    var isControl: Bool
    var collapsed: Bool
    var hiddenHighlights: Int
    var away: Bool
    var unread: Int
    var highlights: Int
    var serverBuffer: BufID
    var buffers: [BufferRow]
}

struct BufferRow: Decodable, Identifiable {
    var id: BufID
    var kind: String
    var name: String
    var unread: Int
    var highlights: Int
    var level: String?
    var joined: Bool
    var online: Bool?
    var typing: Bool
    var avatar: String?
    var pinned: Bool
    var draft: Bool
    var label: String

    var muted: Bool { level == "none" }
}

struct FooterView: Decodable {
    var conn: String
    var nick: String
    var statusText: String
    var state: String
    var away: Bool
}

struct HeaderView: Decodable {
    var id: BufID
    var kind: String
    var title: String
    var topic: String?
    var topicSpans: [SpanView]
    var topicNote: String?
    var subtitle: String?
    var joined: Bool
    var level: String?
    var online: Bool?
    var memberCount: Int
    var showMembers: Bool
    var avatar: String?
    var pinned: Bool
    var canReact: Bool
    var canMonitor: Bool
}

struct NoticeView: Decodable {
    var text: String
    var busy: Bool
}

struct ComposerView: Decodable {
    var buffer: BufID
    var nick: String
    var placeholder: String
    var replyTo: ReplyRef?
    var draft: String
    var caret: Int
    var typing: [String]
    var suggestions: SuggestionsView
    var canUpload: Bool
    var uploading: UInt32
    var splitInto: Int?
}

struct ReplyRef: Decodable, Hashable {
    var nick: String
    var text: String
}

enum SuggestionsView: Decodable {
    case none
    case commands(items: [CommandView], index: Int)
    case emoji(query: String, items: [EmojiView], index: Int)

    private enum Keys: String, CodingKey { case type, items, index, query }

    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: Keys.self)
        switch try c.decode(String.self, forKey: .type) {
        case "commands":
            self = .commands(items: try c.decode([CommandView].self, forKey: .items), index: try c.decode(Int.self, forKey: .index))
        case "emoji":
            self = .emoji(query: try c.decode(String.self, forKey: .query), items: try c.decode([EmojiView].self, forKey: .items),
                          index: try c.decode(Int.self, forKey: .index))
        default:
            self = .none
        }
    }
}

struct CommandView: Decodable, Hashable {
    var name: String
    var usage: String
    var help: String
    var alias: Bool
}

struct EmojiView: Decodable, Hashable {
    var name: String
    var ch: String
}

struct ToastView: Decodable, Identifiable {
    var id: UInt64
    var text: String
    var error: Bool
    var action: String?
}

struct ServerRow: Decodable, Identifiable {
    var config: ServerConfig
    var status: String?
    var conn: String?
    var isBouncer: Bool
    var networks: [BouncerNetwork]
    var id: String { config.id }
}

struct BouncerNetwork: Decodable, Identifiable {
    var id: String
    var name: String
    var host: String
    var port: String
    var tls: Bool
    var nickname: String
    var username: String
    var state: String
    var error: String?
}

enum OsEffect: Decodable {
    case notify(title: String, body: String, tag: UInt64)
    case badge(count: Int)
    case openUrl(String)
    case copy(String)
    case fileReady(String)
    case unknown

    private enum Keys: String, CodingKey { case type, title, body, tag, count, url, text, path }

    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: Keys.self)
        switch try c.decode(String.self, forKey: .type) {
        case "notify":
            self = .notify(title: try c.decode(String.self, forKey: .title), body: try c.decode(String.self, forKey: .body),
                           tag: try c.decode(UInt64.self, forKey: .tag))
        case "badge": self = .badge(count: try c.decode(Int.self, forKey: .count))
        case "openUrl": self = .openUrl(try c.decode(String.self, forKey: .url))
        case "copy": self = .copy(try c.decode(String.self, forKey: .text))
        case "fileReady": self = .fileReady(try c.decode(String.self, forKey: .path))
        default: self = .unknown
        }
    }
}

// ── First run ───────────────────────────────────────────────

struct WelcomeData: Decodable {
    var presets: [PresetView]
    var preset: String?
    var step: String
    var flow: [String]
    var server: ServerConfig
    var saving: Bool
    var failure: String?
    var friendly: Friendly?
    var stages: [StageView]
    var stage: Int
    var status: String
    var nickNote: String?
    var saslFailed: Bool
}

struct PresetView: Decodable, Identifiable, Hashable {
    var id: String
    var label: String
    var blurb: String
    var kind: String
    var host: String
    var port: Int
    var tls: Bool
    var nickLen: Int
    var sasl: Bool?
    var accountNote: String?
    var channels: [String]
}

struct Friendly: Decodable {
    var title: String
    var hint: String
}

struct StageView: Decodable, Hashable {
    var key: String
    var label: String
}

// ── Messages ────────────────────────────────────────────────

struct SpanView: Decodable, Hashable {
    var text: String
    var bold: Bool = false
    var italic: Bool = false
    var underline: Bool = false
    var strike: Bool = false
    var mono: Bool = false
    var fg: Int?
    var bg: Int?
    var href: String?
    var channel: String?

    private enum Keys: String, CodingKey { case text, bold, italic, underline, strike, mono, fg, bg, href, channel }

    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: Keys.self)
        text = try c.decode(String.self, forKey: .text)
        bold = try c.decodeIfPresent(Bool.self, forKey: .bold) ?? false
        italic = try c.decodeIfPresent(Bool.self, forKey: .italic) ?? false
        underline = try c.decodeIfPresent(Bool.self, forKey: .underline) ?? false
        strike = try c.decodeIfPresent(Bool.self, forKey: .strike) ?? false
        mono = try c.decodeIfPresent(Bool.self, forKey: .mono) ?? false
        fg = try c.decodeIfPresent(Int.self, forKey: .fg)
        bg = try c.decodeIfPresent(Int.self, forKey: .bg)
        href = try c.decodeIfPresent(String.self, forKey: .href)
        channel = try c.decodeIfPresent(String.self, forKey: .channel)
    }
}

struct MessagesView: Decodable {
    var buffer: BufID
    var linesRev: UInt64
    var me: String
    var channel: Bool
    var layout: String
    var skipped: Int
    var rows: [RowView]
    var focus: String?
    var flash: UInt64?
    var unread: Int
    var filtered: Bool
}

enum RowView: Decodable, Identifiable {
    case day(key: String, label: String)
    case unread(key: String)
    case line(key: String, cont: Bool, line: LineView)
    case run(key: String, summary: String, clock: String, lines: [LineView])
    case gap(key: String, after: Int64, before: Int64, canFill: Bool)

    private enum Keys: String, CodingKey { case type, key, label, cont, line, summary, clock, lines, after, before, canFill }

    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: Keys.self)
        let key = try c.decode(String.self, forKey: .key)
        switch try c.decode(String.self, forKey: .type) {
        case "day": self = .day(key: key, label: try c.decode(String.self, forKey: .label))
        case "unread": self = .unread(key: key)
        case "line": self = .line(key: key, cont: try c.decode(Bool.self, forKey: .cont), line: try c.decode(LineView.self, forKey: .line))
        case "run":
            self = .run(key: key, summary: try c.decode(String.self, forKey: .summary), clock: try c.decode(String.self, forKey: .clock),
                        lines: try c.decode([LineView].self, forKey: .lines))
        default:
            self = .gap(key: key, after: try c.decode(Int64.self, forKey: .after), before: try c.decode(Int64.self, forKey: .before),
                        canFill: try c.decode(Bool.self, forKey: .canFill))
        }
    }

    var id: String {
        switch self {
        case .day(let k, _), .unread(let k), .line(let k, _, _), .run(let k, _, _, _), .gap(let k, _, _, _): return k
        }
    }
}

struct LineView: Decodable, Identifiable {
    var id: UInt64
    var time: Int64
    var kind: String
    var row: String
    var nick: String
    var nickColor: Int?
    var spans: [SpanView]
    var isSelf: Bool
    var highlight: Bool
    var redacted: Bool
    var prefix: String?
    var reactions: [ReactionView]
    var reply: ReplyRef?
    var clock: String
    var fullTime: String
    var displayName: String?
    var avatar: String?
    var preview: PreviewView?
    var nsfw: Bool
    var glyph: String
    var event: [EventPart]
    var whois: WhoisView?
    var block: BlockView?
    var canReply: Bool
    var canReact: Bool
    var canDelete: Bool

    /// The message as plain text.
    var plain: String { spans.map(\.text).joined() }
}

struct ReactionView: Decodable, Hashable {
    var emoji: String
    var nicks: [String]
    var mine: Bool
}

struct PreviewView: Decodable {
    var url: String
    var ready: Bool
    var kind: String
    var title: String?
    var description: String?
    var site: String?
    var hasImage: Bool
    var width: Double
    var height: Double
    var animated: Bool
    var mediaLabel: String
}

enum EventPart: Decodable {
    case nick(String)
    case text(String)
    case faint(String)
    case mono(String)
    case quote([SpanView])
    case rich([SpanView])
    case joinButton(String)

    private enum Keys: String, CodingKey { case type, text }

    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: Keys.self)
        switch try c.decode(String.self, forKey: .type) {
        case "nick": self = .nick(try c.decode(String.self, forKey: .text))
        case "faint": self = .faint(try c.decode(String.self, forKey: .text))
        case "mono": self = .mono(try c.decode(String.self, forKey: .text))
        case "quote": self = .quote(try c.decode([SpanView].self, forKey: .text))
        case "rich": self = .rich(try c.decode([SpanView].self, forKey: .text))
        case "joinButton": self = .joinButton(try c.decode(String.self, forKey: .text))
        default: self = .text(try c.decode(String.self, forKey: .text))
        }
    }
}

struct WhoisView: Decodable {
    var nick: String
    var userHost: String
    var rows: [WhoisRow]
}

struct WhoisRow: Decodable, Hashable {
    var label: String
    var value: String
    var mono: Bool
    var spans: [SpanView]?
}

struct BlockView: Decodable {
    var title: String
    var spans: [SpanView]
}

// ── Panels ──────────────────────────────────────────────────

enum MemberRow: Decodable, Identifiable {
    case head(title: String, count: Int)
    case member(Member)

    struct Member: Decodable, Hashable {
        var nick: String
        var prefix: String
        var away: Bool
        var account: String?
        var realname: String?
        var displayName: String?
        var color: Int?
        var avatar: String?
        var label: String
    }

    private enum Keys: String, CodingKey { case type, title, count }

    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: Keys.self)
        if try c.decode(String.self, forKey: .type) == "head" {
            self = .head(title: try c.decode(String.self, forKey: .title), count: try c.decode(Int.self, forKey: .count))
        } else {
            self = .member(try Member(from: decoder))
        }
    }

    var id: String {
        switch self {
        case .head(let t, _): return "h:" + t
        case .member(let m): return "m:" + m.nick
        }
    }
}

struct SwitcherRow: Decodable, Identifiable {
    var id_: BufID?
    var join: String?
    var label: String
    var place: String
    var kind: String
    var unread: Int
    var highlights: Int
    var muted: Bool

    private enum CodingKeys: String, CodingKey {
        case id_ = "id"
        case join, label, place, kind, unread, highlights, muted
    }

    var id: String { id_.map { "\($0.conn)/\($0.key)" } ?? "join:\(join ?? "")" }
}

struct NickMenuView: Decodable {
    var nick: String
    var displayName: String?
    var userHost: String?
    var prefix: String
    var online: Bool?
    var away: Bool
    var ignored: Bool
    var account: String?
    var realname: String?
    var isSelf: Bool
    var canMonitor: Bool
    var watched: Bool
    var canModerate: Bool
    var isOp: Bool
    var isVoice: Bool
    var banMask: String
    var avatar: String?
}

struct MessageMenu: Decodable {
    var lineId: UInt64
    var sender: String?
    var canReply: Bool
    var canReact: Bool
    var canDelete: Bool
    var canCopy: Bool
    var link: String?
    var senderIgnored: Bool
}

struct ChannelInfoView: Decodable {
    var name: String
    var topic: String
    var topicSpans: [SpanView]
    var topicNote: String?
    var modes: String
    var modeNotes: [String]
    var members: Int
    var bans: [Ban]
    var canModerate: Bool
    var url: String?

    struct Ban: Decodable, Hashable {
        var mask: String
        var note: String
    }
}

struct MentionView: Decodable, Identifiable {
    var buf: BufID
    var place: String
    var nick: String
    var text: String
    var time: Int64
    var when: String
    var msgid: String?
    var unread: Bool
    var id: String { "\(buf.conn)/\(buf.key)/\(time)/\(msgid ?? "")" }
}

struct BrowserView: Decodable {
    var network: String
    var query: String
    var sort: String
    var sortLabels: [[String]]
    var loading: Bool
    var hasList: Bool
    var total: Int
    var items: [Channel]

    struct Channel: Decodable, Identifiable, Hashable {
        var name: String
        var users: Int
        var topic: String
        var joined: Bool
        var id: String { name }
    }
}

struct SearchView: Decodable {
    var query: String
    var scope: String
    var origin: [String]?
    var busy: Bool
    var more: Bool
    var hasMore: Bool
    var resumed: Bool
    var hits: [Hit]
    var suggestions: [String]
    var filters: [Filter]

    struct Hit: Decodable {
        var buffer: String
        var network: String
        var nick: String
        var parts: [Part]
        var stamp: String
        var reachable: Bool
    }

    /// `[text, matched]`.
    struct Part: Decodable, Hashable {
        var text: String
        var matched: Bool
        init(from decoder: Decoder) throws {
            var c = try decoder.unkeyedContainer()
            text = try c.decode(String.self)
            matched = try c.decode(Bool.self)
        }
    }

    struct Filter: Decodable, Hashable {
        var prefix: String
        var hint: String
        var label: String
    }
}

// ── Config ──────────────────────────────────────────────────

/// `hearth_core::config::ServerConfig`. Missing keys take the engine's defaults.
struct ServerConfig: Codable, Hashable {
    var id = ""
    var name = ""
    var host = ""
    var port = 6697
    var tls = true
    var acceptInvalidCerts = false
    var websocket = false
    var websocketPath = "/"
    var nick = ""
    var username = ""
    var realname = ""
    var password = ""
    var sasl = "none"
    var saslUsername = ""
    var saslPassword = ""
    var saslRequired = false
    var autoconnect = true
    var autojoin: [String] = []
    var perform: [String] = []
    var clientCert = ""
    var proxy = Proxy()
    var pinnedCertSha256 = ""
    var fallbackEncoding = ""

    struct Proxy: Codable, Hashable {
        var kind = "none"
        var host = ""
        var port = 0
        var username = ""
        var password = ""

        init() {}
        init(from decoder: Decoder) throws {
            let c = try decoder.container(keyedBy: CodingKeys.self)
            kind = try c.decodeIfPresent(String.self, forKey: .kind) ?? "none"
            host = try c.decodeIfPresent(String.self, forKey: .host) ?? ""
            port = try c.decodeIfPresent(Int.self, forKey: .port) ?? 0
            username = try c.decodeIfPresent(String.self, forKey: .username) ?? ""
            password = try c.decodeIfPresent(String.self, forKey: .password) ?? ""
        }
    }

    init() {}

    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        func get<T: Decodable>(_ k: CodingKeys, _ d: T) throws -> T { try c.decodeIfPresent(T.self, forKey: k) ?? d }
        id = try get(.id, "")
        name = try get(.name, "")
        host = try get(.host, "")
        port = try get(.port, 6697)
        tls = try get(.tls, true)
        acceptInvalidCerts = try get(.acceptInvalidCerts, false)
        websocket = try get(.websocket, false)
        websocketPath = try get(.websocketPath, "/")
        nick = try get(.nick, "")
        username = try get(.username, "")
        realname = try get(.realname, "")
        password = try get(.password, "")
        sasl = try get(.sasl, "none")
        saslUsername = try get(.saslUsername, "")
        saslPassword = try get(.saslPassword, "")
        saslRequired = try get(.saslRequired, false)
        autoconnect = try get(.autoconnect, true)
        autojoin = try get(.autojoin, [])
        perform = try get(.perform, [])
        clientCert = try get(.clientCert, "")
        proxy = try get(.proxy, Proxy())
        pinnedCertSha256 = try get(.pinnedCertSha256, "")
        fallbackEncoding = try get(.fallbackEncoding, "")
    }

    var json: [String: Any] {
        guard let data = try? JSONEncoder().encode(self) else { return [:] }
        return (try? JSONSerialization.jsonObject(with: data)) as? [String: Any] ?? [:]
    }
}

/// `hearth_model::types::Settings`. Edits go back as a patch of changed keys.
struct Settings: Decodable {
    var theme = "system"
    var layout = "cozy"
    var fontSize = 14
    var clock = "24h"
    var showSeconds = false
    var membership = "collapse"
    var nickColors = true
    var showMembers = true
    var notifyHighlights = true
    var notifyPrivate = true
    var highlightWords: [String] = []
    var sendTyping = true
    var showTyping = true
    var storeLogs = true
    var logRetentionDays = 0
    var linkPreviews = false
    var loadAvatars = false
    var inlineImages = true
    var autoplayAnimations = false
    var autoAwayMinutes = 0
    var ignores: [String] = []
    var aliases: [String: String] = [:]
    var networkHighlights: [String: NetworkHighlights] = [:]

    struct NetworkHighlights: Decodable {
        var words: [String] = []
        var never: [String] = []
    }

    init() {}

    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        func get<T: Decodable>(_ k: CodingKeys, _ d: T) -> T { (try? c.decodeIfPresent(T.self, forKey: k)) ?? d }
        theme = get(.theme, "system")
        layout = get(.layout, "cozy")
        fontSize = get(.fontSize, 14)
        clock = get(.clock, "24h")
        showSeconds = get(.showSeconds, false)
        membership = get(.membership, "collapse")
        nickColors = get(.nickColors, true)
        showMembers = get(.showMembers, true)
        notifyHighlights = get(.notifyHighlights, true)
        notifyPrivate = get(.notifyPrivate, true)
        highlightWords = get(.highlightWords, [])
        sendTyping = get(.sendTyping, true)
        showTyping = get(.showTyping, true)
        storeLogs = get(.storeLogs, true)
        logRetentionDays = get(.logRetentionDays, 0)
        linkPreviews = get(.linkPreviews, false)
        loadAvatars = get(.loadAvatars, false)
        inlineImages = get(.inlineImages, true)
        autoplayAnimations = get(.autoplayAnimations, false)
        autoAwayMinutes = get(.autoAwayMinutes, 0)
        ignores = get(.ignores, [])
        aliases = get(.aliases, [:])
        networkHighlights = get(.networkHighlights, [:])
    }

    private enum CodingKeys: String, CodingKey {
        case theme, layout, fontSize, clock, showSeconds, membership, nickColors, showMembers, notifyHighlights, notifyPrivate
        case highlightWords, sendTyping, showTyping, storeLogs, logRetentionDays, linkPreviews, loadAvatars, inlineImages
        case autoplayAnimations, autoAwayMinutes, ignores, aliases, networkHighlights
    }
}
