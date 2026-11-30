import SwiftUI
import TammaCore

public struct SettingsView: View {
    @Bindable var model: SettingsModel
    @Binding var language: AppLanguage
    @State private var pairing = false
    @State private var replacing = false
    @State private var revoking: PairedDevice?
    @State private var typedName = ""

    public init(model: SettingsModel, language: Binding<AppLanguage>) {
        self.model = model
        _language = language
    }

    public var body: some View {
        Form {
            Section {
                if model.machine != nil {
                    HStack(spacing: 12) {
                        Image(systemName: "desktopcomputer").font(.title2).foregroundStyle(.token(.textSecondary))
                        computerLabel(model).font(.headline)
                        Spacer()
                        Circle().fill(Token(model.routeStatus.isLive ? .completed : .textSecondary)).frame(width: 8, height: 8)
                        L(model.routeStatus.label).font(.caption.bold())
                    }.padding(.vertical, 6)
                } else {
                    ContentUnavailableView { Label { L("No paired workstation") } icon: { Image(systemName: "desktopcomputer") } }
                    description: { L("Use the pairing code from your desktop.") }
                }
                if let issue = model.transportIssue { IssueNotice(issue: issue).font(.footnote) }
            } header: { L("Machines") }
            if !model.devices.isEmpty {
                Section {
                    ForEach(model.devices) { d in
                        HStack {
                            Label(d.name, systemImage: d.platform == "ios" ? "iphone" : "laptopcomputer")
                            Spacer()
                            if model.scan == nil {
                                Button(role: .destructive) { revoking = d; typedName = "" } label: { L("Revoke") }.tapTarget()
                            }
                        }
                    }
                } header: { L("Devices") }
            }
            Section {
                Toggle(isOn: $model.quietHours.enabled) { L("Quiet hours") }.tapTarget()
                Picker(selection: $model.speech) {
                    L("On-device Apple Speech").tag(SpeechEngine.onDeviceApple)
                    L("Off").tag(SpeechEngine.off)
                } label: { L("Voice") }
                Picker(selection: $language) {
                    Text("English").tag(AppLanguage.english)
                    Text("العربية").tag(AppLanguage.arabic)
                } label: { L("Language") }
            }
            Section {
                ForEach(model.queueItems) { item in
                    VStack(alignment: .leading) {
                        queuedItemLabel(item.kind).font(.subheadline)
                        QueueStateBadge(state: item.state)
                        if let f = item.failure { IssueNotice(issue: f.displayIssue).font(.footnote) }
                    }
                }
            } header: { L("Offline queue") }
            Section {
                ForEach(RelayPrivacyStatement.current.points, id: \.self) { L($0).font(.footnote) }
                Text("Version \(RelayPrivacyStatement.current.version) · \(RelayPrivacyStatement.current.effective)")
                    .font(.caption).foregroundStyle(.token(.textSecondary))
            } header: { L("Relay privacy") }
        }
        .navigationTitle(L("Settings"))
        .toolbar {
            Button {
                if model.machine != nil { replacing = true } else { pairing = true }
            } label: { Image(systemName: "plus") }.accessibilityLabel(L("Pair a workstation"))
        }
        .confirmationDialog(L("Replace paired workstation?"), isPresented: $replacing) {
            Button { model.pairing.reset(); pairing = true } label: { L("Pair a workstation") }
        }
        .sheet(isPresented: $pairing) {
            NavigationStack {
                Form { PairingPanel(model: model) }.navigationTitle(L("Pair a workstation"))
                    .toolbar { Button { pairing = false } label: { L("Close") } }
            }
        }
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
    @State private var scanning = false
    @State private var link = ""
    var startPairing: some View {
        VStack(alignment: .leading) {
            #if os(iOS)
            Button { scanning = true } label: { Label { L("Scan desktop QR code") } icon: { Image(systemName: "qrcode.viewfinder") } }
                .sheet(isPresented: $scanning) {
                    PairingScanner { value in
                        scanning = false
                        model.scan?(value)
                    }
                }
            #endif
            SecureField(text: $link) { L("Pairing link") }
            Button {
                model.scan?(link.trimmingCharacters(in: .whitespacesAndNewlines))
                link = ""
            } label: { L("Use pairing link") }.disabled(link.isEmpty)
        }.buttonStyle(.borderless)
    }
    var body: some View {
        switch model.pairing.phase {
        case .idle:
            startPairing
        case .scanned:
            Label { L("Checking your computer…") } icon: { Image(systemName: "checkmark.shield") }
        case .comparing(_, let sas):
            VStack(spacing: 12) {
                L("Does your desktop show this code?").font(.subheadline)
                SASCodeView(code: sas)
                HStack {
                    Button { model.pairing.confirmMatch() } label: { L("Codes match") }.buttonStyle(.borderedProminent)
                    Button(role: .destructive) { model.pairing.rejectMismatch() } label: { L("Codes differ") }.buttonStyle(.bordered)
                }
                .tapTarget()
            }
        case .awaitingHostApproval:
            Label { L("Approve this phone on your desktop") } icon: { Image(systemName: "desktopcomputer") }
        case .paired:
            Label { computerLabel(model) } icon: { Image(systemName: "checkmark.circle") }.foregroundStyle(.token(.success))
        case .failed(let code, _):
            VStack(alignment: .leading) {
                IssueNotice(issue: .init(code: code))
                startPairing
            }
            .foregroundStyle(.token(.danger))
        }
    }
}
