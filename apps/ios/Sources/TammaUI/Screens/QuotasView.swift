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
                LabeledContent("Tokens", value: model.kpis.tokens.formatted())
                LabeledContent("Requests", value: model.kpis.requests.formatted())
                LabeledContent("Cost", value: model.kpis.costUSD.formatted(.currency(code: "USD")))
                ForEach(model.modelBreakdown) { m in
                    LabeledContent(m.model, value: "\(m.tokens.formatted()) · \(m.costUSD.formatted(.currency(code: "USD")))")
                }
            } header: { L("Usage") }
            Section {
                ForEach(LimitWindow.allCases, id: \.self) { w in LimitBar(limit: model.pooled(w)) }
                ForEach(model.recoveredAccounts(now: now)) { a in
                    Label("\(a.displayName) · \(QuotasModel.recoveredBadgeCode)", systemImage: "arrow.counterclockwise.circle")
                        .font(.caption).foregroundStyle(.token(.success))
                }
            } header: { L("Limits") }
            Section {
                ForEach(model.costBreakdown, id: \.bucket) { line in
                    LabeledContent { Text(line.amountUSD, format: .currency(code: "USD")) } label: { L(line.bucket.rawValue.capitalized) }
                }
            } header: { L("Cost") }
        }
        .navigationTitle(L("Quotas"))
    }
}
