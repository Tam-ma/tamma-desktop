import SwiftUI
import TammaCore
import UniformTypeIdentifiers
#if os(iOS)
import AVFoundation
import Speech
#endif

public struct ThreadListView: View {
    @Bindable var model: ThreadsModel
    public init(model: ThreadsModel) { self.model = model }
    public var body: some View {
        List(model.threads) { t in
            Button { model.selectedThreadId = t.id } label: {
                ActivityRow(project: t.projectId, title: Text(verbatim: t.projectName), context: [t.branch].compactMap { $0 },
                        status: t.displayStatus.0, role: t.displayStatus.1)
            }.buttonStyle(.plain)
            .listRowBackground(Rectangle().fill(Token(model.selectedThreadId == t.id ? .surfaceRaised : .surface)))
            .accessibilityAddTraits(model.selectedThreadId == t.id ? .isSelected : [])
        }
        .navigationTitle(L("Threads"))
    }
}

public struct ThreadDetailView: View {
    @Bindable var model: ThreadsModel
    let threadId: String
    let queue: OfflineQueue
    let voiceEnabled: Bool
    @State private var error: CompanionIssue?

    public init(model: ThreadsModel, threadId: String, queue: OfflineQueue, voiceEnabled: Bool = true) {
        self.model = model
        self.threadId = threadId
        self.voiceEnabled = voiceEnabled
        self.queue = queue
    }

    public var body: some View {
        VStack(spacing: 0) {
            ScrollView {
                LazyVStack(alignment: .leading, spacing: 12) {
                    if model.desktopControlsPolicy {
                        if let level = model.reportedAutonomy[threadId] {
                            LabeledContent { Text(level, format: .number) } label: { L("Autonomy") }.quietCard()
                        }
                    } else {
                        AutonomyDialView(dial: model.autonomy) { v in
                        do { try model.requestAutonomy(v) } catch { self.error = CompanionIssue(error) }
                    }
                        .quietCard()
                    }
                    if let t = model.threads.first(where: { $0.id == threadId }) {
                        ForEach(t.messages) { m in
                            if m.author == .user {
                                Text(m.text).padding(12)
                                    .background(.quaternary, in: RoundedRectangle(cornerRadius: 16))
                                    .padding(.leading, 38).frame(maxWidth: .infinity, alignment: .trailing)
                            } else if m.author == .system {
                                if let issue = m.issue {
                                    IssueNotice(issue: issue)
                                } else {
                                    Text(m.text)
                                        .font(.footnote)
                                        .foregroundStyle(.token(.textSecondary))
                                        .textSelection(.enabled)
                                        .frame(maxWidth: .infinity, alignment: .leading)
                                        .quietCard()
                                }
                            } else {
                                if let seconds = m.durationSeconds {
                                    DisclosureGroup {
                                        if let provider = m.provider { Text(provider).font(.caption.monospaced()) }
                                        Text(m.at, style: .time).font(.caption)
                                    } label: {
                                        HStack { L("Worked for"); if seconds < 1 { L("less than a second") } else { Text(Duration.seconds(seconds).formatted(.time(pattern: .minuteSecond))) } }
                                            .font(.caption).foregroundStyle(.token(.textSecondary))
                                    }
                                }
                                if let issue = m.issue {
                                    IssueNotice(issue: issue)
                                } else {
                                    Text(m.text).textSelection(.enabled).frame(maxWidth: .infinity, alignment: .leading)
                                }
                            }
                        }
                        ForEach(t.steerCards) { card in
                            SteerCardView(card: card) { model.toggleSteerCard(threadId: threadId, cardId: card.id) }
                        }
                    }
                    ForEach(queue.pending(targetKey: "thread:\(threadId)")) { item in QueueStateBadge(state: item.state) }
                    if let error { IssueNotice(issue: error).font(.footnote) }
                }
                .padding()
            }
            VoicePromptBar(model: model, threadId: threadId, voiceEnabled: voiceEnabled)
        }
        .background(.token(.surface))
        .navigationTitle(model.threads.first(where: { $0.id == threadId })?.projectName ?? "")
    }
}

/// Editable push-to-talk bar: dictation fills the draft; nothing sends without a tap.
struct VoicePromptBar: View {
    @Bindable var model: ThreadsModel
    let threadId: String

    let voiceEnabled: Bool

    @State private var importing = false
    @State private var error: CompanionIssue?
    @Environment(\.locale) private var locale
    #if os(iOS)
    @State private var transcriber: OnDeviceSpeechTranscriber?
    #endif

    var body: some View {
        VStack(spacing: 4) {
            if let error { IssueNotice(issue: error).font(.footnote) }
            HStack(spacing: 0) {
                Button { importing = true } label: { Image(systemName: "plus").tapTarget() }
                    .accessibilityLabel(L("Insert a text file"))
                TextField(text: Binding(get: { model.draft(threadId) }, set: { model.setDraft(threadId, $0) }), axis: .vertical) {
                    L("Message Tamma…")
                }.textFieldStyle(.plain).lineLimit(1...5)
                #if os(iOS)
                if voiceEnabled {
                    Button { Task { await toggleDictation() } } label: {
                        Image(systemName: transcriber == nil ? "mic" : "stop.circle").tapTarget()
                    }.accessibilityLabel(L("Dictate"))
                }
                #endif
                Button {
                    do { try model.send(threadId: threadId); error = nil } catch { self.error = CompanionIssue(error) }
                } label: { Image(systemName: "arrow.up.circle.fill").font(.title).tapTarget() }
                .disabled(model.draft(threadId).trimmingCharacters(in: .whitespacesAndNewlines).isEmpty)
                .accessibilityLabel(L("Send"))
            }
            .padding(4).background(.regularMaterial, in: RoundedRectangle(cornerRadius: 26))
            .overlay(RoundedRectangle(cornerRadius: 26).strokeBorder(.token(.separator)))
            .shadow(color: .black.opacity(0.08), radius: 7, y: 2)
        }
        .padding(.horizontal, 12).padding(.vertical, 6)
        .fileImporter(isPresented: $importing, allowedContentTypes: [.plainText]) { result in
            do {
                let url = try result.get()
                let scoped = url.startAccessingSecurityScopedResource()
                defer { if scoped { url.stopAccessingSecurityScopedResource() } }
                let file = try FileHandle(forReadingFrom: url)
                defer { try? file.close() }
                let data = try file.read(upToCount: 32769) ?? Data()
                guard data.count <= 32768, let text = String(data: data, encoding: .utf8) else { throw CocoaError(.fileReadInapplicableStringEncoding) }
                model.setDraft(threadId, [model.draft(threadId), text].filter { !$0.isEmpty }.joined(separator: "\n"))
            } catch { self.error = .init(code: "APP.FILE_UNREADABLE") }
        }
        #if os(iOS)
        .onDisappear { transcriber?.stop(); transcriber = nil }
        #endif
    }

    #if os(iOS)
    private func toggleDictation() async {
        if let transcriber { transcriber.stop(); self.transcriber = nil; return }
        let speech = OnDeviceSpeechTranscriber(locale: locale)
        let permission = await withCheckedContinuation { continuation in
            SFSpeechRecognizer.requestAuthorization { continuation.resume(returning: $0 == .authorized) }
        }
        guard permission, speech.isAvailable, await AVAudioApplication.requestRecordPermission() else {
            error = .init(code: "APP.SPEECH_UNAVAILABLE")
            return
        }
        let prefix = model.draft(threadId)
        do {
            try speech.start { text in model.setDraft(threadId, [prefix, text].filter { !$0.isEmpty }.joined(separator: " ")) }
            transcriber = speech
        } catch { self.error = .init(code: "APP.SPEECH_UNAVAILABLE") }
    }
    #endif
}
