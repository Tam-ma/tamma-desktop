// Display only local guidance and a bounded diagnostic code. Host errors can contain
// command names, file paths and content from the user's workspace.
import Foundation

public struct CompanionIssue: Sendable, Codable, Equatable {
    public let code: String

    public init(code: String) {
        self.code = Self.diagnosticCode(code) ?? "APP.UNKNOWN"
    }

    public init(_ error: any Error) {
        if let remote = error as? SaqrError {
            self.init(code: remote.code)
        } else if let queue = error as? QueueError {
            self.init(code: queue.code)
        } else if let decision = error as? InboxModel.InboxError {
            switch decision {
            case .floorNotAcknowledged: self.init(code: "TASK.REVIEW_REQUIRED")
            case .computerOnlyApproval: self.init(code: "APPROVAL.COMPUTER_ONLY")
            default: self.init(code: "TASK.REVISION_CONFLICT")
            }
        } else if error is WorkflowsModel.WorkflowsError {
            self.init(code: "WORKFLOW.NOT_RUNNING")
        } else if let url = error as? URLError {
            self.init(code: "NETWORK." + String(url.errorCode.magnitude))
        } else {
            self.init(code: "APP.UNKNOWN")
        }
    }

    private static func diagnosticCode(_ value: String) -> String? {
        let pattern = #"\A(?:[A-Z][A-Z0-9_]*(?:\.[A-Z0-9_]+)*|-?[0-9]+)\z"#
        guard value.count <= 80, value.range(of: pattern, options: .regularExpression) != nil else { return nil }
        return value
    }

    /// Older desktops supply only last_error, including a free-text routing failure.
    public static func threadFailure(code: String?, reason: String) -> Self {
        if let code, let valid = diagnosticCode(code) { return .init(code: valid) }
        if reason.hasPrefix("no provider chain matches this project/role/task") { return .init(code: "PROVIDER.NOT_CONFIGURED") }
        let prefix = reason.prefix { !$0.isWhitespace && $0 != ":" }
        return .init(code: diagnosticCode(String(prefix)) ?? "THREAD.FAILED")
    }

    /// What a thread row says needs the person: a failed thread always (older desktops send
    /// only `last_error`), and an idle thread when the desktop gave a code for its pause. A
    /// working thread shows nothing: the code belongs to an earlier attempt.
    public static func threadIssue(workState: String?, code: String?, reason: String?) -> Self? {
        switch workState {
        case "failed":
            return threadFailure(code: code, reason: reason ?? "")
        case "idle":
            guard let code, let valid = diagnosticCode(code) else { return nil }
            return .init(code: valid)
        default:
            return nil
        }
    }

    public var messageKey: String {
        switch code {
        case "PROVIDER.NOT_CONFIGURED", "PROVIDER_FAILOVER.CHAIN.EXHAUSTED":
            "No AI provider is ready on your computer yet. Open Tamma on your computer and sign in under Settings → Providers."
        case "APPROVAL.COMPUTER_ONLY":
            "Approve this in Tamma Desktop on the computer where the work runs. From your phone you can decline, stop the run, or ask for a change."
        case "PROVIDER.QUOTA.EXHAUSTED":
            "Your AI provider has reached its usage limit. Check Quotas or choose another provider on your computer."
        case "PROVIDER.ACCOUNT.SIGNED_OUT":
            "Your AI provider account needs you to sign in again. Open Tamma on your computer and sign in under Settings → Providers."
        case "ROLES.NEEDS_RANKING":
            "Choose which AI accounts do this kind of work. Open Tamma on your computer and go to Settings → Agents → Roles."
        case "PROVIDER.CONTEXT_TOO_SMALL":
            "This work is too large for the AI models it can use. Shorten the request, or rank a model with a larger context on your computer."
        case "PROVIDER.WEAKER_MODEL_ONLY":
            "Only a less capable AI model is free for this work. Open Tamma on your computer to choose how to continue."
        case "PROVIDER.SWITCH_APPROVAL_REQUIRED":
            "This work needs your OK to move to another AI account. Open Tamma on your computer to approve the switch."
        case "PROVIDER.UNAVAILABLE":
            "Your AI provider can't take this work right now. It continues when the provider is back, or you can choose another provider on your computer."
        case "THREAD.SUSPENDED":
            "This work is paused. Open Tamma on your computer to see why and continue it."
        case "THREAD.TURN_BUDGET_EXHAUSTED":
            "This agent used all the turns its role allows. Raise the limit on your computer or start a new thread."
        case "THREAD.REVIEW_REJECTED":
            "This work was rejected in review. Send new instructions to try again."
        case "THREAD.RECONCILE_REQUIRED":
            "The last step may have changed files on your computer. Check the work on your computer before continuing."
        case "THREAD.WORKSPACE_UNAVAILABLE":
            "Tamma could not prepare this work's folder. Open Tamma on your computer to check the project."
        case "DISK.FULL":
            "Your computer's disk is full. Open Tamma on your computer and use Free space in Settings → Storage, then continue this work."
        case "THREAD.RESUME_BLOCKED":
            "Your project's rules changed, so this work waits for you. Open Tamma on your computer to review it."
        case "THREAD.TUTORIAL_PENDING":
            "Automation is off until you finish the automation tutorial on your computer. Send a message to continue."
        case "REMOTE.LIVE_REQUIRED", "REMOTE.ROUTE_UNAVAILABLE", "REMOTE.ROUTE_UNKNOWN", "FRAME.REASSEMBLY_TIMEOUT",
             "NETWORK.1001", "NETWORK.1003", "NETWORK.1004", "NETWORK.1005", "NETWORK.1009":
            "Your computer is out of reach. Check your connection and open Tamma on your computer."
        case "PAIRING.SAS_MISMATCH", "PAIRING.HOST_BUNDLE_INVALID", "PAIRING.KEY_MISMATCH", "DPOP.KEY_MISMATCH":
            "The devices could not verify each other. Scan a new pairing code and compare the codes on both screens."
        case "PAIRING.INVITATION_EXPIRED", "PAIRING.INVITATION_UNKNOWN", "PAIRING.INVITATION_USED", "PAIRING.QR_MALFORMED", "PAIRING.REJECTED":
            "This pairing code cannot be used. Open Tamma on your computer and create a new code."
        case "PAIRING.QR_UNSUPPORTED_VERSION":
            "This pairing code needs a newer app. Update Tamma and scan it again."
        case "DEVICE.REVOKED", "DEVICE.GENERATION_FENCED", "DEVICE.KEY_MISMATCH", "DEVICE.REPAIR_REQUIRED", "DEVICE.UNKNOWN":
            "Your computer no longer recognizes this phone. Pair it again in Settings."
        case "TASK.REVISION_CONFLICT", "QUEUE.CONFLICT":
            "This decision has changed. Review the latest version before responding."
        case "WORKFLOW.NOT_RUNNING":
            "This workflow is no longer running. Reopen the workflow list to see its latest status."
        case "TASK.REVIEW_REQUIRED":
            "Review the warning and acknowledge it before responding."
        case "TASK.FEEDBACK_REQUIRED":
            "Describe the changes you want before sending your request."
        case "REMOTE.METHOD_FORBIDDEN", "REMOTE.COMMAND_FAILED":
            "Your computer could not complete this request. Open Tamma on your computer to check it."
        case "QUEUE.EXPIRED", "ENVELOPE.EXPIRED":
            "This item expired before it reached your computer. Send it again if it is still needed."
        case "FRAME.TOO_LARGE", "QUEUE.TOO_LARGE":
            "This item is too large to send. Shorten it and try again."
        case "APP.IDENTITY_LOCKED":
            "Unlock your phone and reopen Tamma to reconnect to your computer."
        case "APP.SAVE_FAILED":
            "Your phone could not save this item. Check your available storage and try again."
        case "APP.FILE_UNREADABLE":
            "Choose a plain text file smaller than 32 KB and try again."
        case "APP.SPEECH_UNAVAILABLE":
            "Dictation is unavailable. Check microphone and speech permissions in Settings or type your message."
        default:
            "Something went wrong. Open Tamma on your computer to check what happened, then try again."
        }
    }
}
