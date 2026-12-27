#if os(macOS)
import AppKit
import SwiftUI
import XCTest
@testable import GiroCrabUI

/// Filters of „Belege & Postbox“: one row where they fit, else below each other.
@MainActor
final class RowOrColumnTests: XCTestCase {
    private func size(width: CGFloat) -> CGSize {
        let host = NSHostingView(rootView: RowOrColumn(spacing: 16, lineSpacing: 6) {
            Color.red.frame(width: 100, height: 20)
            Color.blue.frame(width: 60, height: 30)
        }.frame(maxWidth: width, alignment: .leading).fixedSize(horizontal: false, vertical: true).frame(width: width))
        return host.fittingSize
    }

    func testRowWhereItFitsElseColumn() {
        XCTAssertEqual(size(width: 176).height, 30, accuracy: 0.5) // 100 + 16 + 60
        XCTAssertEqual(size(width: 170).height, 56, accuracy: 0.5) // 20 + 6 + 30
    }
}
#endif
