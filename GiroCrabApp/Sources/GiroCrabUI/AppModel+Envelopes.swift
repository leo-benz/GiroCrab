import Foundation
import GiroCrabCore

/// „Budget“: the envelope budget of the core (`envelopes.rs`).
extension AppModel {
    /// What the budget view shows. `settings == nil`: no budget has been set up.
    struct EnvelopeState: Sendable, Equatable {
        var settings: EnvelopeSettings?
        var months: [EnvelopeMonth] = []
    }

    /// `nil` = locked, cancelled or the vault changed meanwhile (keep what is shown).
    /// A month before the start shows the start month.
    func envelopeState(from month: BudgetMonth, count: Int) async -> EnvelopeState? {
        do {
            return try await vaultOffMain { vault in
                guard let settings = try vault.envelopeSettings() else { return EnvelopeState() }
                let first = max(month, BudgetMonth(year: Int(settings.startYear), month: Int(settings.startMonth)))
                return EnvelopeState(settings: settings, months: try vault.envelopeMonths(
                    year: Int32(first.year), month: UInt32(first.month), count: UInt32(count)))
            }
        } catch {
            errorMessage = "\(error)"
            return nil
        }
    }

    func setEnvelopeAmount(_ cents: Int64, for categoryID: Int64, in month: BudgetMonth) {
        do {
            try vault?.setEnvelopeAmount(year: Int32(month.year), month: UInt32(month.month),
                                         categoryId: categoryID, cents: cents)
        } catch { errorMessage = "\(error)" }
    }

    func setEnvelopeRollover(_ rolls: Bool, for categoryID: Int64, in month: BudgetMonth) {
        do {
            try vault?.setEnvelopeRollover(year: Int32(month.year), month: UInt32(month.month),
                                           categoryId: categoryID, rollsOverspending: rolls)
        } catch { errorMessage = "\(error)" }
    }

    /// The error text, or `nil` when the settings are saved.
    func saveEnvelopeSettings(_ settings: EnvelopeSettings) -> String? {
        do { try vault?.saveEnvelopeSettings(settings: settings) } catch { return "\(error)" }
        return nil
    }

    func deleteEnvelopePlan() {
        do { try vault?.deleteEnvelopePlan() } catch { errorMessage = "\(error)" }
    }

    func envelopeStartBalance(_ month: BudgetMonth, accountIDs: [Int64]) async -> Int64? {
        try? await vaultOffMain {
            try $0.envelopeStartBalance(year: Int32(month.year), month: UInt32(month.month), accountIds: accountIDs)
        }
    }

    /// Accounts an envelope budget can cover: money in EUR. A loan or a depot holds none to assign.
    var envelopeAccounts: [Account] {
        allAccounts.filter {
            !$0.isArchived && ($0.currency.isEmpty || $0.currency.uppercased() == "EUR")
                && ![.brokerage, .loan, .order, .buildingSavings].contains($0.kind)
        }
    }

    /// First settings: the everyday accounts and the categories that count as income.
    func suggestedEnvelopeSettings(start: BudgetMonth) -> EnvelopeSettings {
        let everyday = envelopeAccounts.filter {
            $0.inTotal && [.checking, .creditCard, .paymentService, .cash].contains($0.kind)
        }
        let isIncome = { (c: GiroCrabCore.Category) in c.effectiveRole == .income || c.effectiveRole == .salary }
        let incomeIDs = Set(categories.filter(isIncome).map(\.id))
        return EnvelopeSettings(
            startYear: Int32(start.year), startMonth: UInt32(start.month), startBalanceCents: 0,
            accountIds: everyday.map(\.id),
            // the topmost ones: their sub-categories follow
            income: categories.filter { c in isIncome(c) && !(c.parentId.map(incomeIDs.contains) ?? false) }
                .map { EnvelopeIncome(categoryId: $0.id, nextMonth: false) })
    }

    /// `--demo-seed --view budget`: a budget over three months in the demo vault, never in an own one.
    func seedDemoEnvelopes() {
        guard demoActive, let vault, (try? vault.envelopeSettings()) == .some(nil) else { return }
        let now = BudgetMonth.current(), start = now.adding(-2)
        var settings = suggestedEnvelopeSettings(start: start)
        settings.startBalanceCents = (try? vault.envelopeStartBalance(
            year: Int32(start.year), month: UInt32(start.month), accountIds: settings.accountIds)) ?? 0
        guard saveEnvelopeSettings(settings) == nil else { return }
        // about what is spent: some envelopes keep money, some are overdrawn
        let spent = (try? vault.envelopeMonths(year: Int32(start.year), month: UInt32(start.month), count: 3)) ?? []
        for m in spent {
            for (i, row) in m.rows.enumerated() where !row.isGroup && row.activityCents < 0 {
                let rounded = (-row.activityCents / 50_00 + (i % 4 == 0 ? 0 : 1)) * 50_00
                setEnvelopeAmount(rounded, for: row.categoryId, in: BudgetMonth(m))
            }
        }
    }
}

/// A calendar month that can be counted on and compared.
struct BudgetMonth: Hashable, Comparable, Sendable {
    let year: Int
    let month: Int

    static func current(now: Date = Date()) -> BudgetMonth {
        let c = Calendar(identifier: .gregorian).dateComponents([.year, .month], from: now)
        return BudgetMonth(year: c.year ?? 2025, month: c.month ?? 1)
    }

    func adding(_ months: Int) -> BudgetMonth {
        let index = year * 12 + month - 1 + months
        return BudgetMonth(year: index / 12, month: index % 12 + 1)
    }

    static func < (a: BudgetMonth, b: BudgetMonth) -> Bool { (a.year, a.month) < (b.year, b.month) }

    /// „Januar 2027“
    var title: String { DateText.monthYear(String(format: "%04d-%02d", year, month)) }
}
