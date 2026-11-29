import SwiftUI
import TammaCore

public struct SettingsView: View {
    @Bindable var model: SettingsModel
    @Binding var language: AppLanguage
    @State private var revoking: PairedDevice?
    @State private var typedName = ""

    public init(model: SettingsModel, language: Binding<AppLanguage>) {
        self.model = model
        _language = language
    }

    public var body: some View {
        Form {
            Section { RoutePill(status: model.routeStatus) } header: { L("Route") }
            Section { PairingPanel(model: model) } header: { L("Pair a workstation") }
            Section {
                ForEach(model.devices) { d in
                    HStack {
                        Label(d.name, systemImage: d.platform == "ios" ? "iphone" : "laptopcomputer")
                        Spacer()
                        Button(role: .destructive) { revoking = d; typedName = "" } label: { L("Revoke") }.tapTarget()
                    }
                }
            } header: { L("Devices") }
            Section {
                Toggle(isOn: $model.quietHours.enabled) { L("Quiet hours") }.tapTarget()
                Picker(selection: $model.speech) {
                    L("On-device Apple Speech").tag(SpeechEngine.onDeviceApple)
                    Text("Off").tag(SpeechEngine.off)
                } label: { L("Voice") }
                Picker(selection: $language) {
                    Text("English").tag(AppLanguage.english)
                    Text("العربية").tag(AppLanguage.arabic)
                } label: { L("Language") }
            }
            Section {
                ForEach(model.queueItems) { item in
                    VStack(alignment: .leading) {
                        Text(item.kind).font(.subheadline.monospaced())
                        QueueStateBadge(state: item.state)
                        if let f = item.failure { Text(f.reason).font(.caption).foregroundStyle(.token(.danger)) }
                    }
                }
            } header: { L("Offline queue") }
            Section {
                ForEach(RelayPrivacyStatement.current.points, id: \.self) { Text($0).font(.footnote) }
                Text("Version \(RelayPrivacyStatement.current.version) · \(RelayPrivacyStatement.current.effective)")
                    .font(.caption).foregroundStyle(.token(.textSecondary))
            } header: { L("Relay privacy") }
        }
        .navigationTitle(L("Settings"))
        .sheet(item: $revoking) { d in
            VStack(spacing: 16) {
                Text("Type \u{201C}\(d.name)\u{201D} to revoke this device").font(.headline)
                TextField(d.name, text: $typedName).textFieldStyle(.roundedBorder)
                Button(role: .destructive) {
                    if (try? model.revoke(deviceId: d.id, typedName: typedName)) != nil { revoking = nil }
                } label: { L("Revoke") }
                .disabled(typedName.trimmingCharacters(in: .whitespaces) != d.name)
                .tapTarget()
            }
            .padding()
        }
    }
}

struct PairingPanel: View {
    @Bindable var model: SettingsModel
    var body: some View {
        switch model.pairing.phase {
        case .idle:
            Label("Scan the QR shown on your desktop", systemImage: "qrcode.viewfinder")
        case .scanned(let invite):
            Label("Verifying \(invite.hostId)…", systemImage: "checkmark.shield")
        case .comparing(_, let sas):
            VStack(spacing: 12) {
                Text("Does your desktop show this code?").font(.subheadline)
                SASCodeView(code: sas)
                HStack {
                    Button { model.pairing.confirmMatch() } label: { L("Codes match") }.buttonStyle(.borderedProminent).tint(Color.orc)
                    Button(role: .destructive) { model.pairing.rejectMismatch() } label: { L("Codes differ") }.buttonStyle(.bordered)
                }
                .tapTarget()
            }
        case .awaitingHostApproval:
            Label("Approve this phone on your desktop", systemImage: "desktopcomputer")
        case .paired(let host):
            Label("Paired with \(host)", systemImage: "checkmark.circle").foregroundStyle(.token(.success))
        case .failed(let code, let message):
            VStack(alignment: .leading) {
                Text(message)
                Text(code).font(.caption.monospaced()).foregroundStyle(.token(.textSecondary))
            }
            .foregroundStyle(.token(.danger))
        }
    }
}
