import SwiftUI
import GiroCrabCore

/// Sets the envelope budget up or changes it: start, accounts and when income can be assigned.
struct BudgetSettingsSheet: View {
    @Environment(AppModel.self) private var model
    @Environment(\.dismiss) private var dismiss
    /// `false` = a new budget with suggested settings.
    let exists: Bool
    let changed: () -> Void

    @State private var start: BudgetMonth
    @State private var accountIDs: Set<Int64>
    @State private var timing: BudgetIncomeTiming
    @State private var balanceText: String
    /// The starting balance follows start and accounts until the user types one.
    @State private var balanceIsSuggested: Bool
    @State private var error: String?
    @State private var confirmDelete = false

    init(model: AppModel, current: EnvelopeSettings?, changed: @escaping () -> Void) {
        let settings = current ?? model.suggestedEnvelopeSettings(start: .current())
        exists = current != nil
        self.changed = changed
        _start = State(initialValue: BudgetMonth(year: Int(settings.startYear), month: Int(settings.startMonth)))
        _accountIDs = State(initialValue: Set(settings.accountIds))
        _timing = State(initialValue: BudgetIncomeTiming(settings.income))
        _balanceText = State(initialValue: Money.plain(settings.startBalanceCents))
        _balanceIsSuggested = State(initialValue: current == nil)
    }

    private var balance: Int64? { Money.parseCents(balanceText) }

    /// Accounts of the plan stay listed when they are archived later.
    private var accounts: [Account] {
        let offered = model.envelopeAccounts
        let kept = model.allAccounts.filter { a in accountIDs.contains(a.id) && !offered.contains { $0.id == a.id } }
        return offered + kept
    }

    var body: some View {
        VStack(spacing: 0) {
            Form {
                startSection
                accountSection
                incomeSection
            }
            .formStyle(.grouped)
            if let error {
                Text(error).foregroundStyle(Theme.negative).frame(maxWidth: .infinity, alignment: .leading)
                    .padding(.horizontal, 16).padding(.vertical, 8)
            }
            Divider()
            HStack {
                if exists {
                    Button("Budget löschen …", role: .destructive) { confirmDelete = true }
                }
                Spacer()
                Button("Abbrechen", role: .cancel) { dismiss() }.keyboardShortcut(.cancelAction)
                Button("Speichern", action: save).keyboardShortcut(.defaultAction)
                    .buttonStyle(.borderedProminent).disabled(accountIDs.isEmpty || balance == nil)
            }
            .padding(16)
        }
        .desktopFrame(minWidth: 480, idealWidth: 540, minHeight: 480, idealHeight: 620)
        .task(id: "\(start)#\(accountIDs.sorted())#\(balanceIsSuggested)") {
            guard balanceIsSuggested,
                  let cents = await model.envelopeStartBalance(start, accountIDs: accountIDs.sorted()),
                  !Task.isCancelled, balanceIsSuggested else { return }
            balanceText = Money.plain(cents)
        }
        .confirmationDialog("Budget löschen?", isPresented: $confirmDelete) {
            Button("Löschen", role: .destructive) {
                model.deleteEnvelopePlan()
                changed()
                dismiss()
            }
        } message: {
            Text("Alle verteilten Beträge gehen verloren. Buchungen und Kategorien bleiben unverändert.")
        }
    }

    private var startSection: some View {
        Section {
            Picker("Erster Monat", selection: $start) {
                ForEach(startChoices, id: \.self) { Text($0.title).tag($0) }
            }
            LabeledContent("Startguthaben") {
                HStack {
                    TextField("Startguthaben", text: Binding(get: { balanceText }, set: { typed in
                        if typed != balanceText { balanceIsSuggested = false }
                        balanceText = typed
                    }))
                    .labelsHidden().multilineTextAlignment(.trailing)
                    .appFont(.body, monospacedDigit: true).sensitive(.amounts)
                    Text(Money.symbol("EUR")).foregroundStyle(Theme.secondary)
                }
            }
            Button("Kontostand zum Monatsbeginn übernehmen") { balanceIsSuggested = true }
                .disabled(balanceIsSuggested)
        } header: {
            Text("Start").appSectionHeader()
        } footer: {
            Text("Das Geld auf den gewählten Konten zu Beginn des ersten Monats.")
        }
    }

    /// The last two years, the coming month and the stored start.
    private var startChoices: [BudgetMonth] {
        let now = BudgetMonth.current()
        return Set((-24...1).map { now.adding($0) } + [start]).sorted(by: >)
    }

    private var accountSection: some View {
        Section {
            ForEach(accounts, id: \.id) { account in
                Toggle(isOn: Binding(get: { accountIDs.contains(account.id) }, set: { on in
                    if on { accountIDs.insert(account.id) } else { accountIDs.remove(account.id) }
                })) {
                    HStack {
                        Text(account.name).lineLimit(1).sensitive()
                        Spacer()
                        Text(Money.format(account.balanceCents)).appFont(.callout, monospacedDigit: true)
                            .foregroundStyle(Theme.secondary).fixedSize().sensitive(.amounts)
                    }
                }
            }
        } header: {
            Text("Konten").appSectionHeader()
        } footer: {
            Text("Nur Buchungen dieser Konten zählen, nur in Euro. Vorgemerkte Buchungen zählen, sobald sie den Kontostand verändern.")
        }
    }

    private var incomeSection: some View {
        let income = model.envelopeIncomeCategories
        return Section {
            ForEach(income, id: \.budgetIncomeRowID) { category in
                Picker(selection: Binding(
                    get: { timing.isNextMonth(category, in: income) },
                    set: { timing.set($0, for: category, in: income) }
                )) {
                    Text("Im selben Monat").tag(false)
                    Text("Im nächsten Monat").tag(true)
                } label: {
                    Text(category.path).lineLimit(1).sensitive(.categoryNames)
                }
            }
            if income.isEmpty {
                Text("Keine Kategorie hat die Rolle „Einkommen“ oder „Gehalt“.").foregroundStyle(Theme.secondary)
            }
        } header: {
            Text("Einnahmen").appSectionHeader()
        } footer: {
            Text("Kategorien mit der Rolle „Einkommen“ oder „Gehalt“ sind Geld zum Verteilen, wahlweise erst im Folgemonat. Die Rolle ändern Sie in der Seitenleiste im Kontextmenü der Kategorie unter „Rolle in Auswertungen“.")
        }
    }

    private func save() {
        guard let balance else { return }
        error = model.saveEnvelopeSettings(EnvelopeSettings(
            startYear: Int32(start.year), startMonth: UInt32(start.month), startBalanceCents: balance,
            accountIds: accountIDs.sorted(), income: timing.stored(in: model.envelopeIncomeCategories)))
        guard error == nil else { return }
        changed()
        dismiss()
    }
}

private extension GiroCrabCore.Category {
    /// Not the bare number: an account row of the same form can have it too, and the form then draws
    /// its groups around the wrong rows.
    var budgetIncomeRowID: String { "income-\(id)" }
}
