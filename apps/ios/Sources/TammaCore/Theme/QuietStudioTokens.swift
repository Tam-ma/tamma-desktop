import Foundation

/// Quiet Studio semantic design tokens — platform-neutral so they are unit-testable and shared
/// by SwiftUI, WidgetKit and ActivityKit renderers.
///
/// Warm-grey dark (`#0e0f11` canvas / `#141518` surface), clean light (`#f3f3f5` / `#ffffff`),
/// the purple `orc` accent `#8f7ff7` and the teal direct-steer indicator `#3cc9b6`.
public struct RGBA: Sendable, Hashable, CustomStringConvertible {
    public let red: UInt8
    public let green: UInt8
    public let blue: UInt8
    public let alpha: Double

    public init(hex: UInt32, alpha: Double = 1) {
        red = UInt8((hex >> 16) & 0xFF)
        green = UInt8((hex >> 8) & 0xFF)
        blue = UInt8(hex & 0xFF)
        self.alpha = alpha
    }

    public var hexString: String {
        "#" + [red, green, blue].map { byte in
            let s = String(byte, radix: 16)
            return s.count == 1 ? "0" + s : s
        }.joined()
    }

    public var description: String { hexString }

    /// WCAG relative luminance.
    public var luminance: Double {
        func channel(_ c: UInt8) -> Double {
            let v = Double(c) / 255
            return v <= 0.03928 ? v / 12.92 : pow((v + 0.055) / 1.055, 2.4)
        }
        return 0.2126 * channel(red) + 0.7152 * channel(green) + 0.0722 * channel(blue)
    }

    /// WCAG contrast ratio against another opaque colour.
    public func contrast(with other: RGBA) -> Double {
        let (a, b) = (luminance, other.luminance)
        return (max(a, b) + 0.05) / (min(a, b) + 0.05)
    }
}

public enum ColorScheme: String, Sendable, CaseIterable {
    case dark, light
}

/// Semantic roles (never raw colours in views).
public enum TokenRole: String, Sendable, CaseIterable {
    case canvas, surface, surfaceRaised, separator
    case textPrimary, textSecondary, textTertiary
    case working, input, approval, completed
    case orcAccent, directSteer, success, warning, danger, hatch
}

public enum QuietStudio {
    public static func color(_ role: TokenRole, _ scheme: ColorScheme) -> RGBA {
        switch (role, scheme) {
        case (.working, .light): RGBA(hex: 0x225696)
        case (.working, .dark): RGBA(hex: 0x95BAFF)
        case (.input, .light): RGBA(hex: 0x66449B)
        case (.input, .dark): RGBA(hex: 0xC8A9FF)
        case (.approval, .light): RGBA(hex: 0x884A12)
        case (.approval, .dark): RGBA(hex: 0xF4BD80)
        case (.completed, .light): RGBA(hex: 0x256740)
        case (.completed, .dark): RGBA(hex: 0x83D6A2)
        case (.canvas, .dark): RGBA(hex: 0x0E0F11)
        case (.canvas, .light): RGBA(hex: 0xF3F3F5)
        case (.surface, .dark): RGBA(hex: 0x141518)
        case (.surface, .light): RGBA(hex: 0xFFFFFF)
        case (.surfaceRaised, .dark): RGBA(hex: 0x1B1C20)
        case (.surfaceRaised, .light): RGBA(hex: 0xFAFAFB)
        case (.separator, .dark): RGBA(hex: 0x2A2B30)
        case (.separator, .light): RGBA(hex: 0xE2E2E6)
        case (.textPrimary, .dark): RGBA(hex: 0xECECEF)
        case (.textPrimary, .light): RGBA(hex: 0x141518)
        case (.textSecondary, .dark): RGBA(hex: 0xA4A5AD)
        case (.textSecondary, .light): RGBA(hex: 0x55565E)
        case (.textTertiary, .dark): RGBA(hex: 0x8A8B93)
        case (.textTertiary, .light): RGBA(hex: 0x6E6F77)
        case (.orcAccent, _): RGBA(hex: 0x8F7FF7)
        case (.directSteer, _): RGBA(hex: 0x3CC9B6)
        case (.success, .dark): RGBA(hex: 0x5CCB8A)
        case (.success, .light): RGBA(hex: 0x1E8A4E)
        case (.warning, .dark): RGBA(hex: 0xE8B65A)
        case (.warning, .light): RGBA(hex: 0x9A6A0E)
        case (.danger, .dark): RGBA(hex: 0xF07A7A)
        case (.danger, .light): RGBA(hex: 0xB42323)
        case (.hatch, .dark): RGBA(hex: 0x8A8B93, alpha: 0.45)
        case (.hatch, .light): RGBA(hex: 0x6E6F77, alpha: 0.35)
        }
    }

    /// Minimum interactive target (HIG): every tappable control is at least 44 × 44 pt.
    public static let minimumTapTarget: Double = 44
    public static let cornerRadius: Double = 12
    public static let spacing: Double = 12
}
