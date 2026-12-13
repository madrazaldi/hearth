import SwiftUI

/// One row of the timeline: a day, the unread divider, a gap, a message or a run of joins and parts.
struct RowContent: View {
    @Environment(Store.self) private var store
    let row: RowView
    let layout: String
    @Binding var nick: NickTarget?
    @Binding var image: ViewedImage?
    @Binding var reacting: ReactTarget?
    let flash: UInt64?
    @State private var runOpen = false

    var body: some View {
        switch row {
        case .day(_, let label):
            HStack {
                line
                Text(label).font(.caption.weight(.semibold)).foregroundStyle(Palette.mutedText)
                line
            }
            .padding(.horizontal)
            .padding(.vertical, 10)
            .accessibilityAddTraits(.isHeader)
        case .unread:
            HStack {
                Rectangle().fill(Palette.brand).frame(height: 1)
                Text("New").font(.caption2.weight(.bold)).foregroundStyle(Palette.brand)
            }
            .padding(.horizontal)
            .padding(.vertical, 4)
        case .gap(_, let after, let before, let canFill):
            Button {
                store.act("fill_gap", ["after": after, "before": before, "from_after": false])
            } label: {
                Label("Load the missing messages", systemImage: "ellipsis")
                    .font(.footnote)
                    .frame(maxWidth: .infinity)
                    .padding(.vertical, 8)
            }
            .disabled(!canFill)
            .padding(.horizontal)
        case .run(_, let summary, let clock, let lines):
            VStack(alignment: .leading, spacing: 2) {
                Button { withAnimation(.snappy) { runOpen.toggle() } } label: {
                    HStack(alignment: .firstTextBaseline, spacing: 8) {
                        Image(systemName: runOpen ? "chevron.down" : "chevron.right").font(.caption2)
                        Text(summary).font(.footnote).multilineTextAlignment(.leading)
                        Spacer()
                        Text(clock).font(.caption2.monospacedDigit())
                    }
                    .foregroundStyle(Palette.mutedText)
                }
                .buttonStyle(.plain)
                if runOpen {
                    ForEach(lines) { l in EventRow(line: l, nick: $nick) }
                }
            }
            .padding(.horizontal)
            .padding(.vertical, 3)
        case .line(_, let cont, let l):
            switch l.row {
            case "talk":
                TalkRow(line: l, cont: cont, layout: layout, nick: $nick, image: $image, reacting: $reacting, flashing: flash == l.id)
            case "whois":
                if let w = l.whois { WhoisCard(whois: w, clock: l.clock) }
            case "block":
                if let b = l.block { BlockRow(block: b) }
            default:
                EventRow(line: l, nick: $nick).padding(.horizontal).padding(.vertical, 2)
            }
        }
    }

    private var line: some View { Rectangle().fill(Palette.muted).frame(height: 1) }
}

/// A join, part, mode change, error ... as one sentence.
struct EventRow: View {
    let line: LineView
    @Binding var nick: NickTarget?

    var body: some View {
        HStack(alignment: .firstTextBaseline, spacing: 8) {
            Text(line.glyph).font(.footnote.monospaced()).foregroundStyle(line.kind == "error" ? Palette.destructive : Palette.mutedText)
                .frame(width: 14)
            Text(sentence).font(.footnote).foregroundStyle(line.kind == "error" ? Palette.destructive : Palette.mutedText)
            Spacer(minLength: 0)
            Text(line.clock).font(.caption2.monospacedDigit()).foregroundStyle(Palette.mutedText)
        }
        .accessibilityElement(children: .combine)
    }

    private var sentence: AttributedString {
        var out = AttributedString()
        for part in line.event {
            switch part {
            case .nick(let n):
                var a = AttributedString(n)
                a.font = .footnote.weight(.semibold)
                a.foregroundColor = Palette.text
                a.link = InAppLink.nick(n)
                out += a
            case .text(let t):
                out += AttributedString(t)
            case .faint(let t):
                var a = AttributedString(t)
                a.foregroundColor = Palette.mutedText.opacity(0.7)
                out += a
            case .mono(let t):
                var a = AttributedString(t)
                a.font = .footnote.monospaced()
                out += a
            case .quote(let spans):
                out += AttributedString("\u{201c}") + RichText.attributed(spans, size: 13, base: Palette.text) + AttributedString("\u{201d}")
            case .rich(let spans):
                out += RichText.attributed(spans, size: 13, base: Palette.mutedText)
            case .joinButton(let ch):
                var a = AttributedString("  Join \(ch)")
                a.font = .footnote.weight(.semibold)
                a.foregroundColor = Palette.brand
                a.link = InAppLink.channel(ch)
                out += a
            }
        }
        return out
    }
}

/// A message, action or notice.
struct TalkRow: View {
    @Environment(Store.self) private var store
    let line: LineView
    let cont: Bool
    let layout: String
    @Binding var nick: NickTarget?
    @Binding var image: ViewedImage?
    @Binding var reacting: ReactTarget?
    let flashing: Bool
    @State private var confirmDelete = false

    private var size: CGFloat { CGFloat(store.snapshot?.settings.fontSize ?? 14) + 2 }
    private var nickColor: Color { line.nickColor.map { Palette.rgb($0) } ?? Palette.text }

    var body: some View {
        Group {
            switch layout {
            case "columns": columns
            case "compact": compact
            default: cozy
            }
        }
        .padding(.horizontal)
        .padding(.top, cont ? 1 : 8)
        .padding(.bottom, 1)
        // Full width, so a highlight's tint spans the row and the whole row takes the long press.
        .frame(maxWidth: .infinity, alignment: .leading)
        .background(background)
        .contentShape(Rectangle())
        .contextMenu { menu }
        .confirmationDialog("Delete this message for everyone?", isPresented: $confirmDelete, titleVisibility: .visible) {
            Button("Delete", role: .destructive) { store.act("delete", ["line": line.id]) }
        }
        .accessibilityElement(children: .combine)
        .accessibilityActions {
            if line.canReply { Button("Reply") { store.act("reply", ["line": line.id]) } }
            if line.canReact { Button("React") { reacting = ReactTarget(line: line.id) } }
            Button("Copy") { store.act("copy_line", ["line": line.id]) }
        }
    }

    private var background: Color {
        if flashing { return Palette.brandSoft }
        return line.highlight ? Palette.mention : .clear
    }

    private var cozy: some View {
        HStack(alignment: .top, spacing: 10) {
            if cont {
                Color.clear.frame(width: 36, height: 1)
            } else {
                Button { nick = NickTarget(nick: line.nick) } label: {
                    Avatar(name: line.nick, url: line.avatar, color: line.nickColor, size: 36)
                }
                .buttonStyle(.plain)
                .accessibilityHidden(true)
            }
            VStack(alignment: .leading, spacing: 3) {
                if !cont {
                    HStack(alignment: .firstTextBaseline, spacing: 6) {
                        nickButton
                        Text(line.clock).font(.caption2.monospacedDigit()).foregroundStyle(Palette.mutedText)
                    }
                }
                content
            }
        }
    }

    private var compact: some View {
        VStack(alignment: .leading, spacing: 2) {
            if !cont {
                HStack(alignment: .firstTextBaseline, spacing: 6) {
                    nickButton
                    Text(line.clock).font(.caption2.monospacedDigit()).foregroundStyle(Palette.mutedText)
                }
            }
            content
        }
    }

    private var columns: some View {
        HStack(alignment: .firstTextBaseline, spacing: 8) {
            Text(line.clock).font(.caption2.monospacedDigit()).foregroundStyle(Palette.mutedText)
            Group {
                if cont { Text("") } else { nickButton }
            }
            .frame(width: 86, alignment: .trailing)
            content
        }
    }

    private var nickButton: some View {
        Button { nick = NickTarget(nick: line.nick) } label: {
            HStack(spacing: 2) {
                if let p = line.prefix, !p.isEmpty { Text(p).foregroundStyle(Palette.mutedText) }
                Text(line.displayName ?? line.nick).foregroundStyle(nickColor).lineLimit(1)
            }
            .font(.system(size: size - 1, weight: .semibold))
        }
        .buttonStyle(.plain)
    }

    @ViewBuilder private var content: some View {
        VStack(alignment: .leading, spacing: 4) {
            if let r = line.reply {
                Button { store.act("jump_to_reply", ["line": line.id]) } label: {
                    HStack(spacing: 4) {
                        Image(systemName: "arrowshape.turn.up.left.fill").font(.caption2)
                        Text(r.nick).font(.caption.weight(.semibold))
                        Text(r.text).font(.caption).lineLimit(1)
                    }
                    .foregroundStyle(Palette.mutedText)
                }
                .buttonStyle(.plain)
            }
            if line.redacted {
                Text("Message deleted").italic().font(.system(size: size)).foregroundStyle(Palette.mutedText)
            } else {
                Text(body(for: line)).font(.system(size: size)).foregroundStyle(line.kind == "notice" ? Palette.mutedText : Palette.text)
                    .textSelection(.enabled)
                    .fixedSize(horizontal: false, vertical: true)
            }
            if let p = line.preview { PreviewCard(preview: p, nsfw: line.nsfw, image: $image) }
            if !line.reactions.isEmpty { reactions }
        }
    }

    private func body(for l: LineView) -> AttributedString {
        let text = RichText.attributed(l.spans, size: size)
        switch l.kind {
        case "action":
            var me = AttributedString("\(l.nick) ")
            me.font = .system(size: size).italic()
            me.foregroundColor = nickColor
            var t = text
            t.font = .system(size: size).italic()
            return layout == "cozy" && !cont ? t : me + t
        case "notice":
            var n = AttributedString("Notice: ")
            n.font = .system(size: size, weight: .semibold)
            return n + text
        default:
            return text
        }
    }

    private var reactions: some View {
        FlowLayout(spacing: 6) {
            ForEach(line.reactions, id: \.emoji) { r in
                Button {
                    store.act("react", ["line": line.id, "emoji": r.emoji])
                } label: {
                    HStack(spacing: 4) {
                        Text(r.emoji)
                        Text("\(r.nicks.count)").font(.caption.monospacedDigit())
                    }
                    .padding(.horizontal, 8).padding(.vertical, 3)
                    .background(r.mine ? Palette.brandSoft : Palette.muted, in: Capsule())
                    .overlay(Capsule().stroke(r.mine ? Palette.brand : .clear, lineWidth: 1))
                }
                .buttonStyle(.plain)
                .disabled(!line.canReact || r.mine)
                .accessibilityLabel("\(r.emoji), \(r.nicks.count): \(r.nicks.joined(separator: ", "))")
            }
        }
    }

    @ViewBuilder private var menu: some View {
        if line.canReply {
            Button { store.act("reply", ["line": line.id]) } label: { Label("Reply", systemImage: "arrowshape.turn.up.left") }
        }
        if line.canReact {
            Menu {
                ForEach(["👍", "❤️", "😂", "🎉", "👀", "🙏"], id: \.self) { e in
                    Button(e) { store.act("react", ["line": line.id, "emoji": e]) }
                }
                Button { reacting = ReactTarget(line: line.id) } label: { Label("More reactions…", systemImage: "face.smiling") }
            } label: {
                Label("React", systemImage: "face.smiling")
            }
        }
        if !line.redacted {
            Button { store.act("copy_line", ["line": line.id]) } label: { Label("Copy", systemImage: "doc.on.doc") }
            Button { store.act("quote", ["line": line.id]) } label: { Label("Quote", systemImage: "text.quote") }
        }
        if let link = line.spans.first(where: { $0.href != nil })?.href {
            Button { store.act("open_url", ["url": link]) } label: { Label("Open link", systemImage: "safari") }
            Button { store.act("copy_text", ["text": link]) } label: { Label("Copy link", systemImage: "link") }
        }
        if !line.isSelf {
            Divider()
            Button { store.act("open_query", ["nick": line.nick]) } label: { Label("Message \(line.nick)", systemImage: "bubble.left") }
            Button { store.act("run", ["line": "/whois \(line.nick)"]) } label: { Label("Whois", systemImage: "person.text.rectangle") }
            Button { nick = NickTarget(nick: line.nick) } label: { Label("Profile", systemImage: "person.crop.circle") }
        }
        if line.canDelete {
            Divider()
            Button(role: .destructive) { confirmDelete = true } label: { Label("Delete", systemImage: "trash") }
        }
    }
}

/// A link's card, or the picture itself for image links.
struct PreviewCard: View {
    @Environment(Store.self) private var store
    let preview: PreviewView
    let nsfw: Bool
    @Binding var image: ViewedImage?
    @State private var revealed = false

    var body: some View {
        if !preview.ready {
            EmptyView()
        } else if preview.kind == "image", preview.hasImage {
            picture(maxWidth: preview.width, maxHeight: preview.height)
        } else if preview.kind == "media" {
            Button { store.act("open_url", ["url": preview.url]) } label: {
                HStack(spacing: 10) {
                    Image(systemName: "play.rectangle.fill").font(.title2).foregroundStyle(Palette.brand)
                    VStack(alignment: .leading) {
                        Text(preview.title ?? URL(string: preview.url)?.lastPathComponent ?? preview.url).font(.subheadline.weight(.semibold)).lineLimit(1)
                        Text(preview.mediaLabel).font(.caption).foregroundStyle(Palette.mutedText)
                    }
                }
                .padding(10)
                .frame(maxWidth: 320, alignment: .leading)
                .background(Palette.card, in: RoundedRectangle(cornerRadius: 10))
                .overlay(RoundedRectangle(cornerRadius: 10).stroke(Palette.muted))
            }
            .buttonStyle(.plain)
        } else {
            Button { store.act("open_url", ["url": preview.url]) } label: {
                HStack(alignment: .top, spacing: 0) {
                    Rectangle().fill(Palette.brand).frame(width: 3)
                    VStack(alignment: .leading, spacing: 4) {
                        if let site = preview.site { Text(site).font(.caption).foregroundStyle(Palette.mutedText) }
                        if let t = preview.title { Text(t).font(.subheadline.weight(.semibold)).foregroundStyle(Palette.brand).lineLimit(2) }
                        if let d = preview.description { Text(d).font(.caption).foregroundStyle(Palette.text).lineLimit(3) }
                        if preview.hasImage { picture(maxWidth: min(preview.width, 280), maxHeight: min(preview.height, 160)) }
                    }
                    .padding(10)
                }
                .frame(maxWidth: 340, alignment: .leading)
                .background(Palette.card, in: RoundedRectangle(cornerRadius: 8))
                .clipShape(RoundedRectangle(cornerRadius: 8))
            }
            .buttonStyle(.plain)
        }
    }

    @ViewBuilder private func picture(maxWidth: Double, maxHeight: Double) -> some View {
        let w = maxWidth > 0 ? maxWidth : 240
        let h = maxHeight > 0 ? maxHeight : 180
        // The model's box, scaled down to fit a phone's width at the same shape.
        Color.clear
            .aspectRatio(w / h, contentMode: .fit)
            .frame(maxWidth: w)
            .overlay {
                if let img = store.image(preview.url) {
                    AnimatedImage(image: img, animate: store.snapshot?.settings.autoplayAnimations ?? false || !preview.animated)
                } else {
                    Palette.muted
                }
            }
            .clipShape(RoundedRectangle(cornerRadius: 8))
        .blur(radius: nsfw && !revealed ? 24 : 0)
        .overlay {
            if nsfw && !revealed {
                Text("NSFW · tap to show").font(.caption.weight(.semibold)).padding(6).background(.thinMaterial, in: Capsule())
            }
        }
        .onTapGesture {
            if nsfw && !revealed { revealed = true } else { image = ViewedImage(url: preview.url) }
        }
        .accessibilityLabel(preview.title ?? "Image")
        .accessibilityAddTraits(.isImage)
    }
}

/// A still or animated picture (SwiftUI's `Image` shows only the first frame).
struct AnimatedImage: UIViewRepresentable {
    let image: UIImage
    var animate = true

    func makeUIView(context: Context) -> UIImageView {
        let v = UIImageView()
        v.contentMode = .scaleAspectFill
        v.clipsToBounds = true
        v.setContentCompressionResistancePriority(.defaultLow, for: .horizontal)
        v.setContentCompressionResistancePriority(.defaultLow, for: .vertical)
        return v
    }

    func updateUIView(_ v: UIImageView, context: Context) {
        v.image = animate ? image : (image.images?.first ?? image)
    }
}

struct WhoisCard: View {
    let whois: WhoisView
    let clock: String

    var body: some View {
        VStack(alignment: .leading, spacing: 6) {
            HStack {
                Text(whois.nick).font(.headline)
                Text(whois.userHost).font(.caption.monospaced()).foregroundStyle(Palette.mutedText).lineLimit(1)
                Spacer()
                Text(clock).font(.caption2).foregroundStyle(Palette.mutedText)
            }
            ForEach(whois.rows, id: \.self) { r in
                HStack(alignment: .firstTextBaseline) {
                    Text(r.label).font(.caption).foregroundStyle(Palette.mutedText).frame(width: 74, alignment: .leading)
                    if let spans = r.spans {
                        Text(RichText.attributed(spans, size: 14))
                    } else {
                        Text(r.value).font(r.mono ? .callout.monospaced() : .callout)
                    }
                }
            }
        }
        .padding(12)
        .background(Palette.card, in: RoundedRectangle(cornerRadius: 10))
        .overlay(RoundedRectangle(cornerRadius: 10).stroke(Palette.muted))
        .padding(.horizontal)
        .padding(.vertical, 4)
    }
}

/// MOTD and /help: folded until opened.
struct BlockRow: View {
    let block: BlockView
    @State private var open = false

    var body: some View {
        DisclosureGroup(isExpanded: $open) {
            Text(RichText.attributed(block.spans, size: 12)).font(.caption.monospaced()).textSelection(.enabled)
                .frame(maxWidth: .infinity, alignment: .leading)
        } label: {
            Text(block.title).font(.footnote.weight(.semibold)).foregroundStyle(Palette.mutedText)
        }
        .padding(.horizontal)
        .padding(.vertical, 4)
    }
}

/// Lays children out left to right, wrapping.
struct FlowLayout: Layout {
    var spacing: CGFloat = 6

    func sizeThatFits(proposal: ProposedViewSize, subviews: Subviews, cache: inout ()) -> CGSize {
        let width = proposal.width ?? .infinity
        var x: CGFloat = 0, y: CGFloat = 0, row: CGFloat = 0, widest: CGFloat = 0
        for s in subviews {
            let size = s.sizeThatFits(.unspecified)
            if x > 0 && x + size.width > width {
                y += row + spacing
                x = 0
                row = 0
            }
            x += size.width + spacing
            widest = max(widest, x - spacing)
            row = max(row, size.height)
        }
        return CGSize(width: widest, height: y + row)
    }

    func placeSubviews(in bounds: CGRect, proposal: ProposedViewSize, subviews: Subviews, cache: inout ()) {
        var x = bounds.minX, y = bounds.minY, row: CGFloat = 0
        for s in subviews {
            let size = s.sizeThatFits(.unspecified)
            if x > bounds.minX && x + size.width > bounds.maxX {
                y += row + spacing
                x = bounds.minX
                row = 0
            }
            s.place(at: CGPoint(x: x, y: y), proposal: ProposedViewSize(size))
            x += size.width + spacing
            row = max(row, size.height)
        }
    }
}
