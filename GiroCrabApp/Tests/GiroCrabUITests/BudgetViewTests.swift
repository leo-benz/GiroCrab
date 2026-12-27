import XCTest
import SwiftUI
import GiroCrabCore
@testable import GiroCrabUI

/// „Budget“: the envelope budget on the demo vault. The figures themselves are tested in the core.
@MainActor
final class BudgetViewTests: XCTestCase {
    private func makeModel(_ arguments: String...) -> AppModel {
        AppModel(options: LaunchOptions(arguments: ["--demo-seed"] + arguments, environment: [:]))
    }

    func testMonthsCountAcrossTheYear() {
        let december = BudgetMonth(year: 2026, month: 12)
        XCTAssertEqual(december.adding(1), BudgetMonth(year: 2027, month: 1))
        XCTAssertEqual(december.adding(-12), BudgetMonth(year: 2025, month: 12))
        XCTAssertLessThan(december, december.adding(1))
    }

    func testAsManyMonthsAsFit() {
        func fit(_ width: CGFloat, _ textScale: CGFloat = 1) -> BudgetLayout.Fit { BudgetLayout.fit(width: width, textScale: textScale) }
        XCTAssertEqual(fit(402), .init(months: 1, stacked: true), "an iPhone: names above the amounts")
        XCTAssertEqual(fit(600), .init(months: 1, stacked: false))
        XCTAssertEqual(fit(800), .init(months: 2, stacked: false))
        XCTAssertEqual(fit(800, 1.3), .init(months: 1, stacked: false))
        XCTAssertEqual(fit(3000), .init(months: 3, stacked: false))
    }

    func testWithoutABudgetTheViewOffersToSetOneUp() async throws {
        let loaded = await makeModel().envelopeState(from: .current(), count: 1)
        let state = try XCTUnwrap(loaded)
        XCTAssertNil(state.settings)
        XCTAssertTrue(state.months.isEmpty)
    }

    /// The suggestion covers money in EUR.
    func testSuggestedSettings() throws {
        let model = makeModel()
        let settings = model.suggestedEnvelopeSettings(start: .current())
        XCTAssertFalse(settings.accountIds.isEmpty)
        for id in settings.accountIds {
            let account = try XCTUnwrap(model.account(for: id))
            XCTAssertEqual(account.currency, "EUR")
            XCTAssertFalse([.loan, .brokerage, .order].contains(account.kind))
        }
    }

    /// „Rolle in Auswertungen“ decides what is income, also after the budget was set up.
    func testIncomeFollowsTheRoleOfTheCategory() async throws {
        let model = makeModel("--view", "budget")
        func rows() async throws -> Set<Int64> {
            let state = await model.envelopeState(from: .current(), count: 1)
            return Set(try XCTUnwrap(state?.months.first).rows.map(\.categoryId))
        }
        let before = try await rows()
        XCTAssertFalse(model.envelopeIncomeCategories.isEmpty)
        XCTAssertTrue(before.isDisjoint(with: model.envelopeIncomeCategories.map(\.id)))
        let spending = try XCTUnwrap(model.categories.first { c in
            before.contains(c.id) && !model.categories.contains { $0.parentId == c.id }
        })
        model.setCategoryRole(spending.id, .income)
        XCTAssertTrue(model.envelopeIncomeCategories.contains { $0.id == spending.id })
        let after = try await rows()
        XCTAssertFalse(after.contains(spending.id))
    }

    func testOneChoiceCoversAllIncome() throws {
        let model = makeModel()
        let income = model.envelopeIncomeCategories
        let child = try XCTUnwrap(income.first { c in income.contains { $0.id == c.parentId } })
        let parent = try XCTUnwrap(income.first { $0.id == child.parentId })
        var timing = BudgetIncomeTiming([])
        XCTAssertEqual(timing.common(in: income), false)
        timing.setAll(true, in: income)
        XCTAssertEqual(timing.common(in: income), true)
        XCTAssertTrue(timing.isNextMonth(child, in: income))
        XCTAssertFalse(timing.stored(in: income).contains { $0.categoryId == child.id }, "follows the category above")
        // set per category by an earlier version: kept until one choice is made for all
        let mixed = [EnvelopeIncome(categoryId: parent.id, nextMonth: true), EnvelopeIncome(categoryId: child.id, nextMonth: false)]
        timing = BudgetIncomeTiming(mixed)
        XCTAssertNil(timing.common(in: income))
        XCTAssertEqual(Set(timing.stored(in: income).map(\.categoryId)), [parent.id, child.id])
        timing.setAll(false, in: income)
        XCTAssertEqual(timing.common(in: income), false)
        XCTAssertTrue(timing.stored(in: income).isEmpty)
        timing.setAll(true, in: income)
        // a category that is no income any more is not stored
        XCTAssertTrue(timing.stored(in: []).isEmpty)
    }

    func testAssigningMoneyReducesWhatIsLeftToAssign() async throws {
        let model = makeModel("--view", "budget")
        XCTAssertEqual(model.mainColumn, .budget)
        XCTAssertFalse(model.showsBookingInspector)
        let month = BudgetMonth.current()
        func load() async throws -> EnvelopeMonth {
            let state = await model.envelopeState(from: month, count: 1)
            return try XCTUnwrap(state?.months.first)
        }
        let before = try await load()
        let row = try XCTUnwrap(before.rows.first { !$0.isGroup })
        model.setEnvelopeAmount(row.budgetedCents + 12_34, for: row.categoryId, in: month)
        let after = try await load()
        XCTAssertNil(model.errorMessage)
        XCTAssertEqual(after.toBudgetCents, before.toBudgetCents - 12_34)
        XCTAssertEqual(after.balanceCents, before.balanceCents + 12_34)
    }

    /// A month before the start shows the start month.
    func testNothingBeforeTheStart() async throws {
        let model = makeModel("--view", "budget")
        let state = await model.envelopeState(from: BudgetMonth.current().adding(-30), count: 2)
        XCTAssertEqual(state?.months.map { BudgetMonth($0) },
                       [BudgetMonth.current().adding(-2), BudgetMonth.current().adding(-1)])
    }

    private func row(_ id: Int64, depth: UInt32, group: Bool = false, budgeted: Int64 = 0) -> EnvelopeRow {
        EnvelopeRow(categoryId: id, name: "K\(id)", sfSymbol: "tag", colorHex: "#000000", depth: depth, isGroup: group,
                    budgetedCents: budgeted, activityCents: 0, balanceCents: budgeted, rollsOverspending: false)
    }

    private func month(_ number: UInt32, _ rows: [EnvelopeRow]) -> EnvelopeMonth {
        EnvelopeMonth(year: 2026, month: number, carriedCents: 0, incomeCents: 0, overspentCents: 0, uncategorizedCents: 0,
                      budgetedCents: 0, activityCents: 0, balanceCents: 0, toBudgetCents: 0, heldCents: 0, rows: rows)
    }

    /// A row that only one month has (money directly in a group) lines up with the other months.
    func testLinesOfSeveralMonthsLineUp() {
        let lines = BudgetLine.lines([
            month(1, [row(1, depth: 0, group: true), row(2, depth: 1), row(3, depth: 0)]),
            month(2, [row(1, depth: 0, group: true), row(1, depth: 1, budgeted: 5), row(2, depth: 1), row(3, depth: 0)]),
        ])
        XCTAssertEqual(lines.map(\.categoryID), [1, 1, 2, 3])
        XCTAssertEqual(lines.map(\.isDirect), [false, true, false, false])
        XCTAssertNil(lines[1].cells[0])
        XCTAssertEqual(lines[1].cells[1]?.budgetedCents, 5)

        XCTAssertEqual(BudgetLine.visible(lines, collapsed: [1]).map(\.categoryID), [1, 3])
        XCTAssertEqual(BudgetLine.visible(lines, collapsed: []).count, 4)
    }

    /// Two devices and the shared folder, as with iCloud Drive: the budget set up on one shows on the
    /// other, and amounts edited on both are combined.
    func testBudgetSyncsThroughTheSharedFolder() async throws {
        let root = FileManager.default.temporaryDirectory.appendingPathComponent("gc-budget-sync-\(UUID().uuidString)")
        let shared = root.appendingPathComponent("shared")
        try FileManager.default.createDirectory(at: shared, withIntermediateDirectories: true)
        addTeardownBlock { try? FileManager.default.removeItem(at: root) }
        let key = Data(repeating: 7, count: 32)
        let mac = try AppModel.openSeededDemoVault(at: root.appendingPathComponent("mac.girocrab"), key: key)
        let phone = try Vault.open(path: root.appendingPathComponent("phone.girocrab").path, key: key)
        let macFolder = SyncFolder(dir: shared, deviceID: UUID().uuidString.lowercased())
        let phoneFolder = SyncFolder(dir: shared, deviceID: UUID().uuidString.lowercased())
        func sync() throws {
            for (vault, folder) in [(mac, macFolder), (phone, phoneFolder), (mac, macFolder)] {
                let merged = folder.merge(vault: vault, peers: folder.peers(), remoteKey: nil)
                XCTAssertEqual(merged.errors, [])
                XCTAssertFalse(merged.keyMismatch)
                _ = try folder.write(vault: vault)
            }
        }
        let now = BudgetMonth.current()
        let (year, month) = (Int32(now.year), UInt32(now.month))
        func shown(_ vault: Vault) throws -> EnvelopeMonth {
            try XCTUnwrap(vault.envelopeMonths(year: year, month: month, count: 1).first)
        }
        /// Category names with their figures: the ids differ between the devices.
        func figures(_ vault: Vault) throws -> [String] {
            let m = try shown(vault)
            return ["\(m.toBudgetCents)"]
                + m.rows.map { "\($0.depth) \($0.name) \($0.budgetedCents) \($0.activityCents) \($0.balanceCents)" }.sorted()
        }

        let accounts = try mac.listAccounts().filter { $0.kind == .checking }.map(\.id)
        XCTAssertFalse(accounts.isEmpty)
        try mac.saveEnvelopeSettings(settings: EnvelopeSettings(
            startYear: year, startMonth: month, startBalanceCents: 1_000_00, accountIds: accounts, income: []))
        let rows = try shown(mac).rows.filter { !$0.isGroup }
        try mac.setEnvelopeAmount(year: year, month: month, categoryId: rows[0].categoryId, cents: 40_00)
        try sync()
        XCTAssertEqual(try figures(phone), try figures(mac))

        let onPhone = try XCTUnwrap(shown(phone).rows.first { !$0.isGroup && $0.name == rows[1].name })
        try phone.setEnvelopeAmount(year: year, month: month, categoryId: onPhone.categoryId, cents: 55_00)
        try mac.setEnvelopeAmount(year: year, month: month, categoryId: rows[2].categoryId, cents: 66_00)
        try sync()
        XCTAssertEqual(try figures(phone), try figures(mac))
        XCTAssertEqual(try shown(mac).budgetedCents, 40_00 + 55_00 + 66_00)
    }

    #if os(macOS)
    /// The real table: an amount typed into a field is stored for that category and month when the field is left,
    /// and a text that is no amount changes nothing.
    func testTypedAmountIsStoredWhenTheFieldIsLeft() async throws {
        let model = makeModel("--view", "budget")
        let host = NSHostingView(rootView: BudgetView().environment(model))
        let window = NSWindow(contentRect: NSRect(x: 0, y: 0, width: 520, height: 900),
                              styleMask: [.titled], backing: .buffered, defer: false)
        window.isReleasedWhenClosed = false
        window.contentView = host
        window.makeKeyAndOrderFront(nil)
        defer { window.close() }

        func fields(_ view: NSView) -> [NSTextField] {
            ((view as? NSTextField).map { $0.isEditable ? [$0] : [] } ?? []) + view.subviews.flatMap(fields)
        }
        func settle() async throws { try await Task.sleep(for: .milliseconds(400)) }
        func budgeted() async throws -> [Int64] {
            let state = await model.envelopeState(from: .current(), count: 1)
            return try XCTUnwrap(state?.months.first).rows.filter { !$0.isGroup }.map(\.budgetedCents)
        }
        func type(_ text: String) throws {
            let field = try XCTUnwrap(fields(host).max { a, b in
                a.convert(a.bounds, to: nil).midY < b.convert(b.bounds, to: nil).midY
            }, "no amount field")
            XCTAssertTrue(window.makeFirstResponder(field))
            let editor = try XCTUnwrap(field.currentEditor() as? NSTextView)
            editor.selectAll(nil)
            editor.insertText(text, replacementRange: editor.selectedRange())
        }
        for _ in 0..<20 where fields(host).isEmpty { try await settle() }
        let before = try await budgeted()

        try type("77,50")
        try await settle()
        window.makeFirstResponder(nil)
        try await settle()
        var expected = before
        expected[0] = 77_50
        let stored = try await budgeted()
        XCTAssertEqual(stored, expected)

        try type("abc")
        try await settle()
        window.makeFirstResponder(nil)
        try await settle()
        let unchanged = try await budgeted()
        XCTAssertEqual(unchanged, expected)
        XCTAssertNil(model.errorMessage)
    }
    #endif
}
