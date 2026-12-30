import SwiftUI
import GiroCrabCore

/// "Aufteilen" in the rule editor: a fixed amount of every booking the rule categorises goes to
/// a second category, the rest keeps the rule's own.
struct RuleSplitSection: View {
    @Environment(AppModel.self) private var model
    @Binding var rule: Rule
    @State private var amountText = ""

    var body: some View {
        Section {
            Toggle("Festen Betrag abteilen", isOn: Binding(
                get: { rule.split != nil },
                set: { rule.split = $0 ? RuleSplit(categoryId: 0, amountCents: Self.cents(amountText)) : nil }
            ))
            if let split = rule.split {
                TextField("Betrag", text: $amountText, prompt: Text("0,00"))
                    .sensitive(.amounts)
                    #if os(iOS)
                    .keyboardType(.decimalPad)
                    #endif
                Picker("Kategorie für diesen Betrag", selection: Binding(
                    get: { split.categoryId }, set: { rule.split?.categoryId = $0 }
                )) {
                    Text("Bitte wählen").tag(Int64(0))
                    Divider()
                    ForEach(model.categories) { c in
                        Text(String(repeating: "    ", count: Int(c.depth)) + c.name).tag(c.id)
                    }
                }
                .sensitive(.categoryNames)
            }
        } header: {
            Text("Aufteilen").appSectionHeader()
        } footer: {
            if rule.split != nil {
                Text("Der Rest bekommt die Kategorie der Regel. Buchungen bis zu diesem Betrag werden nicht aufgeteilt, vorgemerkte erst nach der Buchung. Bereits aufgeteilte Buchungen ändern sich nicht.")
                    .appFont(.caption)
                    .foregroundStyle(.secondary)
                    .leadingFooter()
            }
        }
        .onAppear(perform: syncAmount)
        .onChange(of: rule.id) { _, _ in syncAmount() }
        .onChange(of: amountText) { _, text in
            if rule.split != nil { rule.split?.amountCents = Self.cents(text) }
        }
    }

    /// 0 for anything that is no positive amount: such a rule can't be saved.
    static func cents(_ text: String) -> Int64 {
        max(0, Money.parseCents(text) ?? 0)
    }

    private func syncAmount() {
        amountText = rule.split.map { Money.plain($0.amountCents) } ?? ""
    }
}

extension Rule {
    /// The split lacks its amount, its category or a category for the rest.
    var splitIncomplete: Bool {
        guard let split else { return false }
        return split.amountCents <= 0 || split.categoryId == 0 || categoryId == 0
    }
}
