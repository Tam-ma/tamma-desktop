import SwiftUI
import TammaCore

public struct QuotasView: View {
    let model: QuotasModel
    let now: Date
    public init(model: QuotasModel, now: Date) {
        self.model = model
        self.now = now
    }

    public var body: some View {
        List {
            Section {
                if model.reportsUsageTotals {
                    LabeledContent("Tokens", value: model.kpis.tokens.formatted())
                    LabeledContent("Requests", value: model.kpis.requests.formatted())
                    LabeledContent("Cost", value: model.kpis.costUSD.formatted(.currency(code: "USD")))
                } else { L("Usage totals unavailable") }
                ForEach(model.modelBreakdown) { m in
                    LabeledContent(m.model, value: "\(m.tokens.formatted()) · \(m.costUSD.formatted(.currency(code: "USD")))")
                }
            } header: { L("Usage") }
            Section {
                ForEach(model.accounts) { account in
                    LabeledContent(account.displayName, value: account.provider)
                }
                ForEach(LimitWindow.allCases, id: \.self) { w in LimitBar(limit: model.pooled(w)) }
                ForEach(model.recoveredAccounts(now: now)) { a in
                    Label { Text(verbatim: a.displayName + " · ") + L("Available again") } icon: { Image(systemName: "arrow.counterclockwise.circle") }
                        .font(.caption).foregroundStyle(.token(.success))
                }
            } header: { L("Limits") }
            Section {
                if model.costLines.isEmpty { L("Cost unavailable") } else {
                    ForEach(model.costBreakdown, id: \.bucket) { line in
                        LabeledContent { Text(line.amountUSD, format: .currency(code: "USD")) } label: { L(line.bucket.rawValue.capitalized) }
                    }
                }
            } header: { L("Cost") }
        }
        .navigationTitle(L("Quotas"))
    }
}
