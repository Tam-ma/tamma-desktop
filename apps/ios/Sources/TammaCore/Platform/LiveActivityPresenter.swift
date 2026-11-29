/// Renders projector operations (ActivityKit on iOS; a recorder in tests and on macOS).
@MainActor
public protocol LiveActivityPresenter: AnyObject {
    func apply(_ operations: [LiveActivityProjector.Operation]) async
}

@MainActor
public final class RecordingLiveActivityPresenter: LiveActivityPresenter {
    public private(set) var applied: [LiveActivityProjector.Operation] = []
    public init() {}
    public func apply(_ operations: [LiveActivityProjector.Operation]) async { applied.append(contentsOf: operations) }
}
