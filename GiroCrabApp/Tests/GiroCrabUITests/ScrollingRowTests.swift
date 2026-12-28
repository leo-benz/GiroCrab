#if os(macOS)
import AppKit
import GiroCrabCore
import SwiftUI
import XCTest
@testable import GiroCrabUI

/// Rows that scroll in quickly start as a light preview and become full rows once the list calms down.
@MainActor
final class ScrollingRowTests: XCTestCase {
    /// Otherwise the list would move when the full row takes the preview's place.
    func testPreviewHasTheHeightOfTheFullRow() {
        let model = AppModel(options: LaunchOptions(arguments: ["--demo-seed"], environment: [:]))
        // one booking of each kind: tags, split, pending, order, person …
        var kinds = Set<String>()
        let bookings = model.bookings.filter { b in
            kinds.insert("\(b.tags.count) \(b.splitCount) \(b.isPending) \(b.bookingText) \(b.merchant.isPerson) \(b.categorySymbol)").inserted
        }
        XCTAssertGreaterThan(bookings.count, 5)
        XCTAssertTrue(bookings.contains { !$0.tags.isEmpty })
        for markers in [true, false] {
            model.showsAccountMarkers = markers
            for size in AppTextSize.allCases {
                func height(_ view: some View) -> CGFloat {
                    NSHostingView(rootView: view.environment(model).appTextSize(size)
                        .environment(\.bookingDensity, .standard).environment(\.compactBookingWidth, 900)
                        .frame(width: 900)).fittingSize.height
                }
                for b in bookings {
                    XCTAssertEqual(height(LedgerRowPreview(booking: b, isLast: false)),
                                   height(DayCardRow(booking: b, isLast: false, hasDatedDayHeader: true)),
                                   accuracy: 0.5, "\(b.merchant.name), \(size), chips \(markers)")
                }
            }
        }
    }

    func testRowsAreFullUntilTheFirstScroll() {
        let builder = ScrollingRowBuilder()
        XCTAssertFalse(builder.startsWithPreview)
        builder.scrollBegins()
        XCTAssertTrue(builder.startsWithPreview)
    }

    func testRowsWaitWhileTheListMovesFastAndCompleteAfterwards() async throws {
        let builder = ScrollingRowBuilder()
        var completed: [Int] = []
        let ids = (0..<5).map { _ in UUID() }
        for (n, id) in ids.enumerated() { builder.add(id) { completed.append(n) } }
        builder.remove(ids[3]) // scrolled away again
        for step in 1...12 {
            builder.moved(to: CGFloat(step) * 400)
            try await Task.sleep(for: .milliseconds(16))
        }
        XCTAssertEqual(completed, [])
        await builder.task?.value
        XCTAssertEqual(completed, [0, 1, 2, 4])
    }
}
#endif
