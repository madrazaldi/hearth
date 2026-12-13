import SwiftUI
import UIKit

/// Hearth's colours (the desktop's OKLCH tokens, resolved), adapting to light and dark.
enum Palette {
    static let brand = dynamic(dark: 0xF58845, light: 0xCF5604)
    static let background = dynamic(dark: 0x141210, light: 0xFFFFFF)
    static let sidebar = dynamic(dark: 0x0C0A09, light: 0xF4F2EF)
    static let card = dynamic(dark: 0x1B1816, light: 0xFFFFFF)
    static let muted = dynamic(dark: 0x24211F, light: 0xF4F2EF)
    static let mutedText = dynamic(dark: 0x9F9892, light: 0x69625C)
    static let text = dynamic(dark: 0xF5F4F2, light: 0x181514)
    static let ok = dynamic(dark: 0x68CA80, light: 0x2A904B)
    static let warn = dynamic(dark: 0xEEBB58, light: 0xB37903)
    static let destructive = dynamic(dark: 0xFB605F, light: 0xDC2627)
    static let mention = brand.opacity(0.08)
    static let brandSoft = brand.opacity(0.15)

    static func dynamic(dark: Int, light: Int) -> Color {
        Color(UIColor { $0.userInterfaceStyle == .dark ? UIColor(rgb: dark) : UIColor(rgb: light) })
    }

    static func rgb(_ v: Int) -> Color { Color(UIColor(rgb: v)) }

    /// The dot for a connection's state.
    static func state(_ s: String) -> Color {
        switch s {
        case "connected": return ok
        case "connecting": return warn
        default: return mutedText
        }
    }
}

extension UIColor {
    convenience init(rgb: Int) {
        self.init(red: CGFloat((rgb >> 16) & 0xFF) / 255, green: CGFloat((rgb >> 8) & 0xFF) / 255, blue: CGFloat(rgb & 0xFF) / 255, alpha: 1)
    }
}

/// The custom links rich text uses for things that stay in the app.
enum InAppLink {
    static let channelScheme = "hearth-channel"
    static let nickScheme = "hearth-nick"

    static func channel(_ name: String) -> URL? {
        var c = URLComponents()
        c.scheme = channelScheme
        c.host = "x"
        c.queryItems = [URLQueryItem(name: "n", value: name)]
        return c.url
    }

    static func nick(_ name: String) -> URL? {
        var c = URLComponents()
        c.scheme = nickScheme
        c.host = "x"
        c.queryItems = [URLQueryItem(name: "n", value: name)]
        return c.url
    }

    static func value(_ url: URL) -> String? {
        URLComponents(url: url, resolvingAgainstBaseURL: false)?.queryItems?.first { $0.name == "n" }?.value
    }
}

/// mIRC-formatted spans to an attributed string.
enum RichText {
    static func attributed(_ spans: [SpanView], size: CGFloat, base: Color = Palette.text) -> AttributedString {
        var out = AttributedString()
        for s in spans {
            var a = AttributedString(s.text)
            var font: Font = s.mono ? .system(size: size, design: .monospaced) : .system(size: size)
            if s.bold { font = font.bold() }
            if s.italic { font = font.italic() }
            a.font = font
            if s.underline { a.underlineStyle = .single }
            if s.strike { a.strikethroughStyle = .single }
            if let fg = s.fg { a.foregroundColor = color(fg, base: base) }
            if let bg = s.bg { a.backgroundColor = color(bg, base: Palette.background) }
            if let href = s.href, let url = URL(string: href) {
                a.link = url
                a.foregroundColor = Palette.brand
            } else if let ch = s.channel, let url = InAppLink.channel(ch) {
                a.link = url
                a.foregroundColor = Palette.brand
            }
            out += a
        }
        return out
    }

    private static func color(_ v: Int, base: Color) -> Color {
        switch v {
        case -1: return Palette.text
        case -2: return Palette.background
        default: return Palette.rgb(v)
        }
    }
}

/// A round picture, or the person's initial on a tinted disc.
struct Avatar: View {
    @Environment(Store.self) private var store
    let name: String
    let url: String?
    var color: Int?
    var size: CGFloat = 32

    var body: some View {
        Group {
            if let url, let image = store.image(url) {
                Image(uiImage: image).resizable().scaledToFill()
            } else {
                ZStack {
                    (color.map { Palette.rgb($0) } ?? Palette.brand).opacity(0.22)
                    Text(initial).font(.system(size: size * 0.45, weight: .semibold)).foregroundStyle(color.map { Palette.rgb($0) } ?? Palette.brand)
                }
            }
        }
        .frame(width: size, height: size)
        .clipShape(Circle())
        .accessibilityHidden(true)
    }

    private var initial: String {
        name.first { $0.isLetter || $0.isNumber }.map { String($0).uppercased() } ?? "?"
    }
}

/// A count bubble: brand for mentions, muted for plain unread.
struct Badge: View {
    let count: Int
    var mention = false

    var body: some View {
        Text(count > 999 ? "999+" : "\(count)")
            .font(.caption2.weight(.semibold).monospacedDigit())
            .padding(.horizontal, 6)
            .padding(.vertical, 2)
            .background(mention ? Palette.brand : Palette.muted, in: Capsule())
            .foregroundStyle(mention ? Color.white : Palette.mutedText)
    }
}
