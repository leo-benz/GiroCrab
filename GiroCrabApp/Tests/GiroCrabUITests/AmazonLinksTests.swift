import XCTest
import GiroCrabCore
@testable import GiroCrabUI

@MainActor
final class AmazonLinksTests: XCTestCase {
    /// The sheet's way from the listed matches to linked charges and back.
    func testMatchesAreLinkedAndReleased() async throws {
        let model = AppModel(options: LaunchOptions(arguments: ["--demo-seed"], environment: [:]))
        model.openAmazonLinks()
        try await wait { model.amazonLinkPlan != nil }
        let first = try XCTUnwrap(model.amazonLinkPlan?.matches.first)
        XCTAssertTrue(model.showAmazonLinks)
        model.applyAmazonLinks([first.bookingId])
        try await wait { model.amazonLinkPlan?.linked.map(\.bookingId) == [first.bookingId] }
        try await wait { !model.amazonLinksBusy }
        model.unlinkAmazonCharge(first.bookingId)
        try await wait { model.amazonLinkPlan?.linked.isEmpty == true }
        model.closeAmazonLinks()
        XCTAssertNil(model.amazonLinkPlan)
        XCTAssertFalse(model.showAmazonLinks)
    }

    private func wait(_ done: () -> Bool) async throws {
        for _ in 0..<500 where !done() { try await Task.sleep(for: .milliseconds(10)) }
        XCTAssertTrue(done())
    }
}
