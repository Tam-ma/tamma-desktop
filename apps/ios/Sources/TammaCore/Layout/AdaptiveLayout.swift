/// Size-class-driven layout: a 1-column tab bar on compact iPhone, a 2-column split on
/// regular-width iPad, Stage Manager windows and near-square foldable aspect ratios, and a
/// 3-column split when there is room. All surface state lives in the models, never in the
/// view tree, so a transition preserves drafts, thread cursor, diff scroll and decision state.
public enum LayoutMode: String, Sendable, Equatable {
    case compactTabs, twoColumn, threeColumn

    public var columns: Int {
        switch self {
        case .compactTabs: 1
        case .twoColumn: 2
        case .threeColumn: 3
        }
    }
}

public enum SizeClass: Sendable, Equatable { case compact, regular }

public struct LayoutContext: Sendable, Equatable {
    public var horizontal: SizeClass
    public var width: Double
    public var height: Double
    public init(horizontal: SizeClass, width: Double, height: Double) {
        self.horizontal = horizontal
        self.width = width
        self.height = height
    }

    public var aspect: Double { height > 0 ? width / height : 1 }
}

public enum AdaptiveLayoutEngine {
    public static let threeColumnMinWidth = 1_000.0

    public static func mode(for ctx: LayoutContext) -> LayoutMode {
        guard ctx.horizontal == .regular else { return .compactTabs }
        // Near-square inner displays (foldables, small Stage Manager windows) get two columns
        // even when wide, so the detail column never collapses below a readable width.
        let nearSquare = ctx.aspect > 0.8 && ctx.aspect < 1.25
        return ctx.width >= threeColumnMinWidth && !nearSquare ? .threeColumn : .twoColumn
    }
}

/// The surface / item selection shared by the tab bar and the split sidebar, so switching
/// between them lands on the same place.
public struct NavigationSelection: Sendable, Equatable {
    public var surface: CompanionSurface
    public var mode: LayoutMode
    public init(surface: CompanionSurface = .inbox, mode: LayoutMode = .compactTabs) {
        self.surface = surface
        self.mode = mode
    }

    public mutating func apply(_ ctx: LayoutContext) { mode = AdaptiveLayoutEngine.mode(for: ctx) }
}
