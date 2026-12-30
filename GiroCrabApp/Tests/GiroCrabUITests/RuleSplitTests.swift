import XCTest
import GiroCrabCore
@testable import GiroCrabUI

@MainActor
final class RuleSplitTests: XCTestCase {
    func testAmountTextBecomesPositiveCentsOrNothing() {
        XCTAssertEqual(RuleSplitSection.cents("120,50"), 12_050)
        XCTAssertEqual(RuleSplitSection.cents("-120,50"), 0)
        XCTAssertEqual(RuleSplitSection.cents("abc"), 0)
        XCTAssertEqual(RuleSplitSection.cents(""), 0)
    }

    func testRuleNeedsAmountAndBothCategoriesToSplit() {
        let model = AppModel(options: LaunchOptions(arguments: ["--demo-seed"], environment: [:]))
        var rule = model.newRuleDraft()
        XCTAssertFalse(rule.splitIncomplete, "a rule without a split")
        rule.categoryId = 1
        rule.split = RuleSplit(categoryId: 2, amountCents: 12_000)
        XCTAssertFalse(rule.splitIncomplete)
        rule.split?.amountCents = 0
        XCTAssertTrue(rule.splitIncomplete)
        rule.split = RuleSplit(categoryId: 0, amountCents: 12_000)
        XCTAssertTrue(rule.splitIncomplete)
        rule.split = RuleSplit(categoryId: 2, amountCents: 12_000)
        rule.categoryId = 0
        XCTAssertTrue(rule.splitIncomplete)
    }

    func testSavedRuleKeepsItsSplit() async throws {
        let model = AppModel(options: LaunchOptions(arguments: ["--demo-seed"], environment: [:]))
        let ids = model.categories.prefix(2).map(\.id)
        var rule = model.newRuleDraft()
        rule.name = "Hausgeld"
        rule.pattern = "Muster WEG"
        rule.categoryId = ids[0]
        rule.split = RuleSplit(categoryId: ids[1], amountCents: 12_000)
        let result = try await model.saveRule(rule, onlyUncategorized: true)
        let saved = try XCTUnwrap(result)
        XCTAssertEqual(model.rules.first { $0.id == saved.id }?.split, rule.split)
    }
}
