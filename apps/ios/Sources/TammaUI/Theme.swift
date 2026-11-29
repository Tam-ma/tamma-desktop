import SwiftUI
import TammaCore

public extension Color {
    init(_ rgba: RGBA) {
        self.init(.sRGB, red: Double(rgba.red) / 255, green: Double(rgba.green) / 255, blue: Double(rgba.blue) / 255, opacity: rgba.alpha)
    }
}

extension TammaCore.ColorScheme {
    init(_ scheme: SwiftUI.ColorScheme) { self = scheme == .dark ? .dark : .light }
}

/// Resolves a Quiet Studio role for the current appearance.
struct Token: ShapeStyle {
    let role: TokenRole
    init(_ role: TokenRole) { self.role = role }
    func resolve(in environment: EnvironmentValues) -> Color {
        Color(QuietStudio.color(role, .init(environment.colorScheme)))
    }
}

extension ShapeStyle where Self == Token {
    static func token(_ role: TokenRole) -> Token { Token(role) }
}

/// Guarantees a 44 × 44 pt hit area (HIG) without changing the visual size.
struct TapTarget: ViewModifier {
    func body(content: Content) -> some View {
        content
            .frame(minWidth: QuietStudio.minimumTapTarget, minHeight: QuietStudio.minimumTapTarget)
            .contentShape(Rectangle())
    }
}

extension View {
    func tapTarget() -> some View { modifier(TapTarget()) }

    func quietCard() -> some View {
        padding(QuietStudio.spacing)
            .background(.token(.surface), in: RoundedRectangle(cornerRadius: QuietStudio.cornerRadius, style: .continuous))
            .overlay(RoundedRectangle(cornerRadius: QuietStudio.cornerRadius, style: .continuous).strokeBorder(.token(.separator)))
    }
}

/// Localized text from this module's EN / AR tables.
func L(_ key: String) -> Text { Text(LocalizedStringKey(key), bundle: .module) }

public extension Color {
    /// The `orc` accent and the direct-steer teal are scheme-invariant.
    static let orc = Color(QuietStudio.color(.orcAccent, .dark))
    static let directSteer = Color(QuietStudio.color(.directSteer, .dark))
}
