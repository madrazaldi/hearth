import PhotosUI
import SwiftUI
import UniformTypeIdentifiers

/// The message box. The model owns the text (history recall, completion and
/// `:emoji:` change it too), so every edit goes to it and its answer comes back.
struct ComposerBar: View {
    @Environment(Store.self) private var store
    let composer: ComposerView
    @Binding var reacting: ReactTarget?
    @State private var text = ""
    @State private var selection: TextSelection?
    @State private var buffer: BufID?
    /// The text and caret (UTF-16) the model has, so only real changes go back to it:
    /// an edit resets history recall and completion, and starts a typing notification.
    @State private var sent = ""
    @State private var sentCaret = 0
    @State private var photo: PhotosPickerItem?
    @State private var importing = false
    @State private var picking = false
    @State private var coloring = false
    @FocusState private var focused: Bool

    var body: some View {
        VStack(spacing: 0) {
            suggestions
            if let r = composer.replyTo {
                HStack(spacing: 6) {
                    Image(systemName: "arrowshape.turn.up.left.fill").foregroundStyle(Palette.brand)
                    Text("Replying to ").foregroundStyle(Palette.mutedText) + Text(r.nick).bold()
                    Text(r.text).lineLimit(1).foregroundStyle(Palette.mutedText)
                    Spacer()
                    Button { store.act("cancel_reply") } label: { Image(systemName: "xmark.circle.fill") }
                        .foregroundStyle(Palette.mutedText)
                        .accessibilityLabel("Cancel reply")
                }
                .font(.footnote)
                .padding(.horizontal)
                .padding(.vertical, 6)
            }
            HStack(alignment: .bottom, spacing: 8) {
                tools
                TextField(composer.placeholder, text: $text, selection: $selection, axis: .vertical)
                    .lineLimit(1...6)
                    .focused($focused)
                    .textInputAutocapitalization(.sentences)
                    .padding(.horizontal, 12)
                    .padding(.vertical, 8)
                    .background(Palette.muted, in: RoundedRectangle(cornerRadius: 18))
                    .onKeyPress(keys: [.return, .tab, .upArrow, .downArrow, .escape]) { press in key(press) }
                    .accessibilityLabel("Message")
                Button(action: send) {
                    Image(systemName: "arrow.up.circle.fill").font(.system(size: 30))
                }
                .disabled(text.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty)
                .accessibilityLabel("Send")
            }
            .padding(.horizontal, 10)
            .padding(.vertical, 8)
            status
        }
        .background(.bar)
        .onAppear { adopt(composer.draft, composer.caret) }
        .onChange(of: composer.buffer) { _, _ in adopt(composer.draft, composer.caret) }
        // The model changed the text on its own (a reply, a quote, a nick from the menu).
        .onChange(of: composer.draft) { _, d in if d != text { adopt(d, composer.caret) } }
        .onChange(of: text) { _, _ in sync() }
        .onChange(of: selection) { _, _ in sync() }
        .onChange(of: photo) { _, item in if let item { upload(item) } }
        .fileImporter(isPresented: $importing, allowedContentTypes: [.item], allowsMultipleSelection: true) { result in
            if case .success(let urls) = result { urls.forEach(upload(file:)) }
        }
        .sheet(isPresented: $picking) {
            EmojiPicker { e in insert(e) }
        }
        .sheet(isPresented: $coloring) {
            ColorPicker16 { n in format(color: n) }
        }
    }

    private var caret: Int {
        guard let selection, case .selection(let range) = selection.indices else { return text.utf16.count }
        return text.utf16.distance(from: text.startIndex, to: range.lowerBound)
    }

    private var selectedRange: (Int, Int) {
        guard let selection, case .selection(let range) = selection.indices else { return (text.utf16.count, text.utf16.count) }
        return (text.utf16.distance(from: text.startIndex, to: range.lowerBound), text.utf16.distance(from: text.startIndex, to: range.upperBound))
    }

    /// Take the model's text and caret.
    private func adopt(_ draft: String, _ caret: Int) {
        buffer = composer.buffer
        let caret = min(caret, draft.utf16.count)
        sent = draft
        sentCaret = caret
        text = draft
        let i = draft.utf16.index(draft.startIndex, offsetBy: caret)
        selection = TextSelection(insertionPoint: i)
    }

    private func apply(_ reply: [String: Any]) {
        guard let d = reply["draft"] as? String else { return }
        let c = reply["caret"] as? Int ?? d.utf16.count
        if d != text || c != caret {
            adopt(d, c)
        } else {
            sent = d
            sentCaret = c
        }
    }

    /// Tell the model what changed in the field since it last heard: the text, or only the caret.
    private func sync() {
        guard buffer == composer.buffer else { return }
        if text != sent {
            apply(store.act("composer_edit", ["text": text, "caret": caret]))
        } else if caret != sentCaret {
            sentCaret = caret
            store.act("composer_caret", ["caret": caret])
        }
    }

    private func send() {
        sync()
        apply(store.act("composer_submit"))
    }

    private func insert(_ s: String) {
        let (a, b) = selectedRange
        apply(store.act("composer_insert", ["text": s, "start": a, "end": b]))
    }

    private func format(code: String) {
        let (a, b) = selectedRange
        apply(store.act("composer_wrap", ["start": a, "end": b, "code": code]))
    }

    private func format(color: Int) {
        let (a, b) = selectedRange
        apply(store.act("composer_color", ["start": a, "end": b, "color": color]))
    }

    /// Hardware keys: Return sends (Shift+Return is a new line), Tab completes, arrows recall history.
    private func key(_ press: KeyPress) -> KeyPress.Result {
        let name: String
        switch press.key {
        case .return: name = "enter"
        case .tab: name = "tab"
        case .upArrow: name = "up"
        case .downArrow: name = "down"
        case .escape: name = "escape"
        default: return .ignored
        }
        if name == "enter" && press.modifiers.contains(.shift) { return .ignored }
        sync()
        let reply = store.act("composer_key", ["key": name, "shift": press.modifiers.contains(.shift)])
        apply(reply)
        switch reply["outcome"] as? String {
        case "handled", "sent": return .handled
        case "blur":
            focused = false
            return .handled
        default: return .ignored
        }
    }

    private var tools: some View {
        HStack(spacing: 6) {
            if composer.canUpload {
                PhotosPicker(selection: $photo, matching: .images) {
                    Image(systemName: "photo").font(.system(size: 20)).foregroundStyle(Palette.mutedText)
                }
                .accessibilityLabel("Send a photo")
            }
            Menu {
                if composer.canUpload {
                    Button { importing = true } label: { Label("Attach a file", systemImage: "doc") }
                }
                Button { picking = true } label: { Label("Emoji", systemImage: "face.smiling") }
                Section("Format") {
                    Button { format(code: "\u{02}") } label: { Label("Bold", systemImage: "bold") }
                    Button { format(code: "\u{1D}") } label: { Label("Italic", systemImage: "italic") }
                    Button { format(code: "\u{1F}") } label: { Label("Underline", systemImage: "underline") }
                    Button { coloring = true } label: { Label("Colour", systemImage: "paintpalette") }
                }
            } label: {
                Image(systemName: "plus.circle").font(.system(size: 24)).foregroundStyle(Palette.mutedText)
            }
            .accessibilityLabel("More: attach, emoji and format")
        }
        .padding(.bottom, 4)
    }

    @ViewBuilder private var status: some View {
        let typing = composer.typing
        if !typing.isEmpty || composer.uploading > 0 || composer.splitInto != nil {
            HStack(spacing: 10) {
                if !typing.isEmpty {
                    Text(typing.count == 1 ? "\(typing[0]) is typing…" : "\(typing.joined(separator: ", ")) are typing…")
                }
                if composer.uploading > 0 {
                    ProgressView().controlSize(.mini)
                    Text("Uploading…")
                }
                if let n = composer.splitInto {
                    Label("Will be sent as \(n) messages", systemImage: "exclamationmark.triangle").foregroundStyle(Palette.warn)
                }
                Spacer()
            }
            .font(.caption)
            .foregroundStyle(Palette.mutedText)
            .padding(.horizontal)
            .padding(.bottom, 6)
        }
    }

    @ViewBuilder private var suggestions: some View {
        switch composer.suggestions {
        case .commands(let items, let index):
            SuggestionList(count: items.count) { i in
                Button { apply(store.act("composer_pick_command", ["index": i])) } label: {
                    HStack {
                        Text("/" + items[i].name).font(.callout.monospaced().weight(.semibold))
                        Text(items[i].usage).font(.caption.monospaced()).foregroundStyle(Palette.mutedText)
                        Spacer()
                        Text(items[i].help).font(.caption).foregroundStyle(Palette.mutedText).lineLimit(1)
                    }
                    .padding(.horizontal).padding(.vertical, 6)
                    .background(i == index ? Palette.muted : .clear)
                }
                .buttonStyle(.plain)
            }
        case .emoji(_, let items, let index):
            SuggestionList(count: items.count) { i in
                Button { apply(store.act("composer_pick_emoji", ["index": i])) } label: {
                    HStack {
                        Text(items[i].ch)
                        Text(":\(items[i].name):").font(.callout).foregroundStyle(Palette.mutedText)
                        Spacer()
                    }
                    .padding(.horizontal).padding(.vertical, 6)
                    .background(i == index ? Palette.muted : .clear)
                }
                .buttonStyle(.plain)
            }
        case .none:
            EmptyView()
        }
    }

    private func upload(_ item: PhotosPickerItem) {
        // Loading can take a while (iCloud); the photo goes where it was picked, even after a switch.
        let target = composer.buffer.json
        Task {
            defer { photo = nil }
            guard let data = try? await item.loadTransferable(type: Data.self) else { return }
            let type = item.supportedContentTypes.first ?? .jpeg
            let ext = type.preferredFilenameExtension ?? "jpg"
            store.act("upload", ["name": "photo.\(ext)", "mime": type.preferredMIMEType ?? "image/jpeg", "data": data.base64EncodedString(), "buffer": target])
        }
    }

    private func upload(file url: URL) {
        let scoped = url.startAccessingSecurityScopedResource()
        defer { if scoped { url.stopAccessingSecurityScopedResource() } }
        guard let data = try? Data(contentsOf: url) else { return }
        let mime = UTType(filenameExtension: url.pathExtension)?.preferredMIMEType ?? ""
        store.act("upload", ["name": url.lastPathComponent, "mime": mime, "data": data.base64EncodedString()])
    }
}

private struct SuggestionList<Row: View>: View {
    let count: Int
    @ViewBuilder let row: (Int) -> Row

    var body: some View {
        ScrollView {
            LazyVStack(spacing: 0) {
                ForEach(0..<count, id: \.self) { i in row(i) }
            }
        }
        .frame(maxHeight: min(CGFloat(count) * 36, 220))
        .background(Palette.card)
        .overlay(alignment: .top) { Divider() }
    }
}

/// The 16 basic mIRC colours, as the desktop's palette button offers them.
struct ColorPicker16: View {
    let pick: (Int) -> Void
    @Environment(\.dismiss) private var dismiss
    @Environment(\.colorScheme) private var scheme

    private static let dark = [0xF2F2F2, 0x6B6B6B, 0x6F8FD6, 0x7FB069, 0xE5705F, 0xB26A52, 0xB58AD8, 0xE39B4C,
                               0xE3CF62, 0x98D67F, 0x5FB3B3, 0x78D2D9, 0x82A6F2, 0xE188C6, 0x8C8C8C, 0xBDBDBD]
    private static let light = [0xFFFFFF, 0x1E1E1E, 0x2F4FA8, 0x3F7A2C, 0xC2412F, 0x7C3B24, 0x7A3FA5, 0xC06A14,
                                0xA58A0A, 0x4B9A2D, 0x1F7F7F, 0x1C8E99, 0x3864D0, 0xB0398D, 0x6F6F6F, 0xA8A8A8]
    private static let names = ["White", "Black", "Blue", "Green", "Red", "Brown", "Purple", "Orange",
                                "Yellow", "Light green", "Cyan", "Light cyan", "Light blue", "Pink", "Grey", "Light grey"]

    var body: some View {
        NavigationStack {
            LazyVGrid(columns: Array(repeating: GridItem(.flexible()), count: 4), spacing: 14) {
                ForEach(0..<16, id: \.self) { i in
                    Button {
                        pick(i)
                        dismiss()
                    } label: {
                        Circle().fill(Palette.rgb((scheme == .dark ? Self.dark : Self.light)[i]))
                            .frame(width: 44, height: 44)
                            .overlay(Circle().stroke(Palette.mutedText.opacity(0.4)))
                    }
                    .accessibilityLabel(Self.names[i])
                }
            }
            .padding()
            .navigationTitle("Text colour")
            .navigationBarTitleDisplayMode(.inline)
        }
        .presentationDetents([.height(320)])
    }
}

/// Every emoji, searchable by name.
struct EmojiPicker: View {
    @Environment(Store.self) private var store
    @Environment(\.dismiss) private var dismiss
    let pick: (String) -> Void
    @State private var query = ""

    var body: some View {
        NavigationStack {
            ScrollView {
                LazyVGrid(columns: Array(repeating: GridItem(.flexible()), count: 7), spacing: 8) {
                    ForEach(results, id: \.name) { e in
                        Button {
                            pick(e.ch)
                            dismiss()
                        } label: {
                            Text(e.ch).font(.system(size: 30))
                        }
                        .accessibilityLabel(e.name.replacingOccurrences(of: "_", with: " "))
                    }
                }
                .padding()
            }
            .searchable(text: $query, placement: .navigationBarDrawer(displayMode: .always), prompt: "Search emoji")
            .navigationTitle("Emoji")
            .navigationBarTitleDisplayMode(.inline)
            .toolbar { ToolbarItem(placement: .cancellationAction) { Button("Cancel") { dismiss() } } }
        }
        .presentationDetents([.medium, .large])
    }

    private var results: [EmojiView] {
        store.read("emoji", ["query": query], as: [EmojiView].self) ?? []
    }
}
