#if os(macOS)
import GiroCrabCore
import XCTest
@testable import GiroCrabUI

/// A click or an arrow key marks the row at once; the inspector follows a moment later.
@MainActor
final class InspectorFollowTests: XCTestCase {
    private var model: AppModel!
    private var rows: [Booking] = []

    override func setUp() async throws {
        model = AppModel(options: LaunchOptions(arguments: ["--demo-seed"], environment: [:]))
        rows = Array(model.visibleBookings.prefix(6))
        XCTAssertEqual(rows.count, 6)
        model.selectedBookingID = rows[0].id
    }

    override func tearDown() async throws { model = nil; rows = [] }

    func testInspectorFollowsAClickWithItsHistory() async throws {
        model.selectBooking(rows[1].id, fromListClick: true)
        XCTAssertEqual(model.selectedBooking?.id, rows[1].id)
        XCTAssertEqual(model.selectedBookingIDs, [rows[1].id])
        XCTAssertEqual(model.inspectorBooking?.id, rows[0].id)

        await model.inspectorLagTask?.value
        XCTAssertEqual(model.inspectorBooking?.id, rows[1].id)
        await model.merchantStatsTask?.value
        XCTAssertEqual(model.merchantStats?.key, rows[1].merchant.key)
    }

    func testHeldArrowKeyShowsOnlyTheLastBooking() async throws {
        for _ in 0..<4 { model.moveSelection(1) }
        XCTAssertEqual(model.selectedBookingID, rows[4].id)
        XCTAssertEqual(model.inspectorBooking?.id, rows[0].id)
        await model.inspectorLagTask?.value
        XCTAssertEqual(model.inspectorBooking?.id, rows[4].id)
    }

    /// Jumps and „Notiz bearbeiten“ need the inspector of the new booking right away.
    func testOtherSelectionsTakeTheInspectorAlongAtOnce() async throws {
        model.moveSelection(1)
        model.selectedBookingID = rows[3].id
        XCTAssertEqual(model.inspectorBooking?.id, rows[3].id)

        // double-click: the first click selected the row already
        model.selectBooking(rows[2].id, fromListClick: true)
        model.editNote(for: rows[2])
        XCTAssertEqual(model.inspectorBooking?.id, rows[2].id)
        XCTAssertEqual(model.pendingNoteFocus, rows[2].id)
    }

    func testNoOldBookingAfterAMultipleSelectionOrWithoutASelection() {
        model.selectBooking(rows[1].id, toggle: true, fromListClick: true)
        XCTAssertTrue(model.isMultiSelection)
        model.moveSelection(1)
        XCTAssertEqual(model.inspectorBooking?.id, rows[2].id)

        model.moveSelection(1)
        model.selectedBookingID = nil
        XCTAssertNil(model.inspectorBooking)
        model.selectBooking(rows[4].id, fromListClick: true)
        XCTAssertEqual(model.inspectorBooking?.id, rows[4].id)
    }

    func testLockingDropsTheBookingStillShown() {
        model.moveSelection(1)
        XCTAssertNotNil(model.laggingInspectorBooking)
        model.releaseVaultState()
        XCTAssertNil(model.laggingInspectorBooking)
        XCTAssertNil(model.inspectorBooking)
    }
}
#endif
