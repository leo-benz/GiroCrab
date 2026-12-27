#if os(macOS)
import AppKit
import GiroCrabCore
import SwiftUI
import XCTest
@testable import GiroCrabUI

/// Switching between the views of the main column: the clicked row first, then the view, and the booking
/// list stays built behind the others.
@MainActor
final class ViewSwitchTests: XCTestCase {
    private var model: AppModel!

    override func setUp() async throws {
        model = AppModel(options: LaunchOptions(arguments: ["--demo-seed"], environment: [:]))
    }

    override func tearDown() async throws { model = nil }

    func testColumnFollowsASidebarClickAfterItsRow() async throws {
        let row = model.sidebarRowSelection(for: .wealth)
        model.selectFromSidebar(.wealth)
        XCTAssertTrue(row.isSelected)
        XCTAssertEqual(model.mainColumn, .bookings)
        await model.columnTask?.value
        XCTAssertEqual(model.mainColumn, .wealth)
        XCTAssertNil(model.columnTask)
    }

    func testQuickClicksShowOnlyTheLastView() async throws {
        model.selectFromSidebar(.wealth)
        let first = try XCTUnwrap(model.columnTask)
        model.selectFromSidebar(.planned)
        await first.value
        XCTAssertEqual(model.mainColumn, .bookings, "the skipped view is not built")
        await model.columnTask?.value
        XCTAssertEqual(model.mainColumn, .planned)
    }

    /// Back to an account before the view came: it must not appear, nor the account without its data.
    func testBackToAnAccountDropsThePendingView() async throws {
        let account = try XCTUnwrap(model.allAccounts.first { $0.kind == .creditCard })
        model.selectFromSidebar(.wealth)
        let pending = try XCTUnwrap(model.columnTask)
        model.selectFromSidebar(.account(account.id))
        XCTAssertNil(model.columnTask)
        await pending.value
        await model.selectionLoadTask?.value
        XCTAssertEqual(model.shownSelection, .account(account.id))
        XCTAssertTrue(model.bookings.allSatisfy { $0.accountId == account.id })
    }

    /// What the hidden list and its header show stays as it was.
    func testHiddenListKeepsItsSelection() throws {
        let account = try XCTUnwrap(model.allAccounts.first { $0.kind == .checking })
        model.sidebarSelection = .account(account.id)
        let title = model.bookingBandTitle, balance = try XCTUnwrap(model.headerBalance).cents
        model.sidebarSelection = .budget
        XCTAssertEqual(model.shownSelection, .budget)
        XCTAssertEqual(model.listSelection, .account(account.id))
        XCTAssertEqual(model.bookingBandTitle, title)
        XCTAssertEqual(model.headerBalance?.cents, balance)
        XCTAssertNotEqual(model.title, title)
        XCTAssertFalse(model.hasDiagram)
        XCTAssertTrue(model.listHasDiagram)
        model.sidebarSelection = .allAccounts
        XCTAssertEqual(model.listSelection, .allAccounts)
    }

    /// The same scroll view is on screen before and after Vermögen; a depot starts without it.
    func testBookingListStaysBuiltBehindOtherViews() async throws {
        let window = NSWindow(contentRect: NSRect(x: 0, y: 0, width: 1400, height: 900),
                              styleMask: [.titled], backing: .buffered, defer: false)
        window.isReleasedWhenClosed = false
        window.alphaValue = 0
        window.contentView = NSHostingView(rootView: MainSplitView().environment(model))
        window.orderFront(nil)
        defer { window.orderOut(nil); window.contentView = nil }
        func lists(_ view: NSView) -> [NSScrollView] {
            ((view as? NSScrollView).map { [$0] } ?? []) + view.subviews.flatMap(lists)
        }
        func tallest() -> NSScrollView? {
            lists(window.contentView!).filter { !($0.documentView is NSTableView) }
                .max { ($0.documentView?.frame.height ?? 0) < ($1.documentView?.frame.height ?? 0) }
        }
        try await Task.sleep(for: .milliseconds(500))
        let list = try XCTUnwrap(tallest())
        model.sidebarSelection = .budget
        try await Task.sleep(for: .milliseconds(300))
        XCTAssertNotNil(list.window)
        model.sidebarSelection = .allAccounts
        try await Task.sleep(for: .milliseconds(300))
        XCTAssertTrue(tallest() === list)
        let depot = try XCTUnwrap(model.allAccounts.first { model.depotKind(of: $0.id) == .securities })
        model.sidebarSelection = .account(depot.id)
        try await Task.sleep(for: .milliseconds(300))
        XCTAssertNil(list.window)
    }
}
#endif
