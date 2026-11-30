import SwiftUI
import TammaCore

public struct ThreadListView: View {
    @Bindable var model: ThreadsModel
    public init(model: ThreadsModel) { self.model = model }
    public var body: some View {
        List(model.threads, selection: $model.selectedThreadId) { t in
            VStack(alignment: .leading, spacing: 4) {
                Text(t.projectName).font(.headline)
                Text(t.messages.last?.text ?? "").font(.subheadline).lineLimit(2).foregroundStyle(.token(.textSecondary))
            }
            .tapTarget()
            .tag(t.id)
        }
        .navigationTitle(L("Threads"))
    }
}

public struct ThreadDetailView: View {
    @Bindable var model: ThreadsModel
    let threadId: String
    let queue: OfflineQueue
    @State private var error: String?

    public init(model: ThreadsModel, threadId: String, queue: OfflineQueue) {
        self.model = model
        self.threadId = threadId
        self.queue = queue
    }

    public var body: some View {
        VStack(spacing: 0) {
            ScrollView {
                LazyVStack(alignment: .leading, spacing: 12) {
                    if model.desktopControlsPolicy {
                        if let level = model.reportedAutonomy[threadId] {
                            LabeledContent("Autonomy", value: String(level)).quietCard()
                        }
                    } else {
                        AutonomyDialView(dial: model.autonomy) { v in
                        do { try model.requestAutonomy(v) } catch { self.error = (error as? SaqrError)?.message ?? "\(error)" }
                    }
                        .quietCard()
                    }
                    if let t = model.threads.first(where: { $0.id == threadId }) {
                        ForEach(t.messages) { m in
                            Text(m.text)
                                .padding(10)
                                .frame(maxWidth: .infinity, alignment: m.author == .user ? .trailing : .leading)
                                .background(Token(m.author == .user ? .surfaceRaised : .surface), in: RoundedRectangle(cornerRadius: 10))
                        }
                        ForEach(t.steerCards) { card in
                            SteerCardView(card: card) { model.toggleSteerCard(threadId: threadId, cardId: card.id) }
                        }
                    }
                    ForEach(queue.pending(targetKey: "thread:\(threadId)")) { item in QueueStateBadge(state: item.state) }
                    if let error { Text(error).font(.footnote).foregroundStyle(.token(.danger)) }
                }
                .padding()
            }
            VoicePromptBar(model: model, threadId: threadId)
        }
        .background(.token(.canvas))
    }
}

/// Editable push-to-talk bar: dictation fills the draft; nothing sends without a tap.
struct VoicePromptBar: View {
    @Bindable var model: ThreadsModel
    let threadId: String

    var body: some View {
        HStack(spacing: 8) {
            TextField(text: Binding(get: { model.draft(threadId) }, set: { model.setDraft(threadId, $0) }), axis: .vertical) {
                L("Message orc")
            }
            .textFieldStyle(.roundedBorder)
            .lineLimit(1...5)
            Button {
                if model.voice == .listening { model.cancelVoice() } else { model.startListening() }
            } label: {
                Image(systemName: model.voice == .listening ? "waveform" : "mic")
            }
            .tapTarget()
            .accessibilityLabel(L("Hold to talk"))
            Button {
                _ = try? model.send(threadId: threadId)
            } label: {
                Image(systemName: "arrow.up.circle.fill").font(.title2)
            }
            .tint(Color.orc)
            .tapTarget()
            .disabled(model.draft(threadId).trimmingCharacters(in: .whitespacesAndNewlines).isEmpty)
            .accessibilityLabel(L("Send"))
        }
        .padding(10)
        .background(.token(.surface))
    }
}
