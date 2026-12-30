import SwiftUI
import GiroCrabCore

/// "Aufteilen" in the rule editor: a fixed amount or a share of every booking the rule categorises goes to
/// a second category, the rest keeps the rule's own.
struct RuleSplitSection: View {
    @Environment(AppModel.self) private var model
    @Binding var rule: Rule
    /// The amount, or the percentage when `isShare`.
    @State private var amountText = ""
    @State private var isShare = false

    var body: some View {
        Section {
            Toggle("Einen Teil abteilen", isOn: Binding(
                get: { rule.split != nil },
                set: { rule.split = $0 ? Self.split(amountText, isShare: isShare, categoryId: 0) : nil }
            ))
            if let split = rule.split {
                Picker("Art", selection: $isShare) {
                    Text("Fester Betrag").tag(false)
                    Text("Prozent").tag(true)
                }
                .pickerStyle(.segmented)
                TextField(isShare ? "Anteil in %" : "Betrag", text: $amountText, prompt: Text("0,00"))
                    .sensitive(.amounts)
                    #if os(iOS)
                    .keyboardType(.decimalPad)
                    #endif
                Picker("Kategorie für diesen Teil", selection: Binding(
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
                Text(isShare
                     ? "Der Rest bekommt die Kategorie der Regel. Der Anteil wird auf den Cent gerundet. Vorgemerkte Buchungen werden erst nach der Buchung aufgeteilt. Bereits aufgeteilte Buchungen ändern sich nicht."
                     : "Der Rest bekommt die Kategorie der Regel. Buchungen bis zu diesem Betrag werden nicht aufgeteilt, vorgemerkte erst nach der Buchung. Bereits aufgeteilte Buchungen ändern sich nicht.")
                    .appFont(.caption)
                    .foregroundStyle(.secondary)
                    .leadingFooter()
            }
        }
        .onAppear(perform: syncAmount)
        .onChange(of: rule.id) { _, _ in syncAmount() }
        .onChange(of: amountText) { _, _ in store() }
        .onChange(of: isShare) { _, _ in store() }
    }

    /// 0 for anything that is no positive amount: such a rule can't be saved.
    static func cents(_ text: String) -> Int64 {
        max(0, Money.parseCents(text) ?? 0)
    }

    /// `text` as an amount or a percentage; a percentage outside 0–100 counts as none.
    static func split(_ text: String, isShare: Bool, categoryId: Int64) -> RuleSplit {
        let value = cents(text)
        guard isShare else { return RuleSplit(categoryId: categoryId, amountCents: value) }
        return RuleSplit(categoryId: categoryId, amountCents: 0, shareBp: value < 10_000 ? value : 0)
    }

    private func store() {
        guard let split = rule.split else { return }
        rule.split = Self.split(amountText, isShare: isShare, categoryId: split.categoryId)
    }

    private func syncAmount() {
        isShare = (rule.split?.shareBp ?? 0) != 0
        amountText = rule.split.map { Money.plain(isShare ? $0.shareBp : $0.amountCents) } ?? ""
    }
}

extension Rule {
    /// The split lacks its amount or share, its category or a category for the rest.
    var splitIncomplete: Bool {
        guard let split else { return false }
        return (split.amountCents <= 0 && split.shareBp <= 0) || split.categoryId == 0 || categoryId == 0
    }
}
