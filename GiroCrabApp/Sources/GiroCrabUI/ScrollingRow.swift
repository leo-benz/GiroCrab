#if os(macOS)
import SwiftUI
import GiroCrabCore

/// Decides which booking rows are built in full. A full row (menus, drag and drop, tooltips, text selection,
/// popovers, privacy cover) takes some 8 ms to build; at a fast scroll five new ones a frame left 20 frames
/// a second. While the list moves, new rows appear as `LedgerRowPreview`; once it slows down they are replaced by
/// full ones, a few per frame.
@MainActor
final class ScrollingRowBuilder {
    /// Points per second below which rows are completed while the list still moves.
    nonisolated static let calmSpeed: Double = 1200
    private static let settle: Duration = .milliseconds(80)
    private static let tick: Duration = .milliseconds(16)

    private var offset: CGFloat?
    private var lastMove: ContinuousClock.Instant?
    private(set) var speed: Double = 0
    /// Rows waiting for their full version, in the order they appeared.
    private var waiting: [(id: UUID, complete: () -> Void)] = []
    private(set) var task: Task<Void, Never>?

    private var isMoving: Bool { lastMove.map { ContinuousClock.now - $0 < Self.settle } ?? false }
    /// From the first scroll on, every new row starts as a preview: the frame a scroll begins with builds
    /// its rows before the list reports that it moves. Until then (a new list, a picture) rows are full at once.
    private(set) var startsWithPreview = false

    /// The user puts the fingers down or turns the wheel.
    func scrollBegins() { startsWithPreview = true }

    func moved(to new: CGFloat) {
        let now = ContinuousClock.now
        startsWithPreview = true
        defer { offset = new; lastMove = now }
        guard let offset, let lastMove else { return }
        let seconds = max((now - lastMove) / .seconds(1), 0.004)
        speed = abs(Double(new - offset)) / seconds
    }

    func add(_ id: UUID, complete: @escaping () -> Void) {
        waiting.append((id, complete))
        guard task == nil else { return }
        task = Task { [weak self] in
            while let self, !self.waiting.isEmpty, !Task.isCancelled {
                try? await Task.sleep(for: Self.tick)
                self.completeNext()
            }
            self?.task = nil
        }
    }

    /// The row left the list before it was completed.
    func remove(_ id: UUID) { waiting.removeAll { $0.id == id } }

    private func completeNext() {
        let moving = isMoving
        if moving, speed > Self.calmSpeed { return }
        for row in waiting.prefix(moving ? 1 : 2) { row.complete() }
        waiting.removeFirst(min(moving ? 1 : 2, waiting.count))
    }
}

/// A booking row of the stream: the full `DayCardRow`, or a light stand-in while the list scrolls.
struct ScrollingBookingRow: View {
    @Environment(AppModel.self) private var model
    @Environment(\.bookingDensity) private var density
    @Environment(\.reportRedaction) private var redaction
    let builder: ScrollingRowBuilder
    let booking: Booking
    let isLast: Bool
    var balance: RunningBalance?
    var striped = false
    var hasDatedDayHeader = false
    var hasRunningBalanceColumn = false
    @State private var isComplete: Bool
    @State private var id = UUID()

    init(builder: ScrollingRowBuilder, booking: Booking, isLast: Bool, balance: RunningBalance?, striped: Bool,
         hasDatedDayHeader: Bool, hasRunningBalanceColumn: Bool) {
        self.builder = builder
        self.booking = booking
        self.isLast = isLast
        self.balance = balance
        self.striped = striped
        self.hasDatedDayHeader = hasDatedDayHeader
        self.hasRunningBalanceColumn = hasRunningBalanceColumn
        _isComplete = State(initialValue: !builder.startsWithPreview)
    }

    var body: some View {
        // The preview has the height of the two-line row only, and nothing on it is covered for privacy.
        if isComplete || density != .standard || !redaction.isEmpty {
            DayCardRow(booking: booking, isLast: isLast, balance: balance, striped: striped,
                       hasDatedDayHeader: hasDatedDayHeader, hasRunningBalanceColumn: hasRunningBalanceColumn)
        } else {
            LedgerRowPreview(booking: booking, isLast: isLast, striped: striped)
                .contentShape(Rectangle())
                .onTapGesture {
                    isComplete = true
                    model.selectBooking(booking.id, fromListClick: true)
                    model.focusListToken &+= 1
                }
                .onAppear { builder.add(id) { isComplete = true } }
                .onDisappear { builder.remove(id) }
                // the selected row (arrow keys, a jump) shows its highlight right away
                .onChange(of: model.selectedBookingIDs.contains(booking.id), initial: true) { _, selected in
                    if selected { isComplete = true }
                }
        }
    }
}

/// What a booking row of the standard density shows, drawn in one canvas: at a fast scroll every view in a row
/// counts, and as nested views the same picture took three times as long. Nothing here can be clicked, and
/// details only the full row has (tags, notes, order items) are missing for a moment. Its height is the one
/// of `BookingRow` (`BookingLedgerColumns.contentHeight`), so the list does not move when the full row follows.
struct LedgerRowPreview: View {
    @Environment(AppModel.self) private var model
    @Environment(\.textScale) private var scale
    @Environment(\.surfaceStyle) private var surfaceStyle
    @Environment(\.compactBookingWidth) private var width
    @Environment(\.negativeAmountStyle) private var negativeStyle
    @Environment(\.hiddenCategoryChipAccounts) private var hiddenCategoryChipAccounts
    @Environment(\.showsCategoryChips) private var showsCategoryChips
    let booking: Booking
    let isLast: Bool
    var striped = false

    private var name: String { booking.merchant.name.isEmpty ? booking.bookingText : booking.merchant.name }

    var body: some View {
        let markers = model.showsAccountMarkers
        let marker = markers ? (symbol: model.accountSymbol(booking.accountId), label: model.accountShortLabel(booking.accountId),
                                color: model.accountColor(booking.accountId)) : nil
        let logo = model.cachedLogo(for: booking.merchant)
        let uncategorized = model.uncategorizedLabel
        let order = AmazonOrderRef.parse(purpose: booking.purpose, merchantDomain: booking.merchantDomain,
                                         bookingText: booking.bookingText)
        let surface = Theme.surfaces(surfaceStyle)
        VStack(spacing: 0) {
            Canvas { context, size in
                var row = Pen(context: context, size: size, scale: scale, markers: markers)
                row.fill((striped ? surface.rowAlternate : surface.row).color)
                if booking.isPending { row.hatch() }
                drawStatusAndSignet(&row, logo: logo)
                drawAmount(&row, order: order)
                drawText(&row, marker: marker, uncategorized: uncategorized, order: order)
            }
            .frame(height: BookingLedgerColumns.contentHeight(scale: scale, markers: markers) + 20)
            if !isLast { Divider() }
        }
        .frame(maxWidth: .infinity)
        .accessibilityElement(children: .ignore)
        .accessibilityLabel(Text(verbatim: name))
    }

    /// The canvas with the few things the row needs of it.
    private struct Pen {
        var context: GraphicsContext
        let size: CGSize
        let scale: CGFloat
        var middle: CGFloat { size.height / 2 }
        let markers: Bool
        /// Distance of the two text lines from the middle of the row (the account chip is a little taller).
        var lineOffset: CGFloat { (BookingLedgerColumns.contentHeight(scale: scale, markers: false) + 2) / 4 + (markers ? 0.75 : 0) }

        func fill(_ color: Color) { context.fill(Path(CGRect(origin: .zero, size: size)), with: .color(color)) }

        func hatch() {
            var path = Path()
            for x in stride(from: -size.height, to: size.width, by: 14) {
                path.move(to: CGPoint(x: x, y: size.height))
                path.addLine(to: CGPoint(x: x + size.height, y: 0))
            }
            var faint = context
            faint.opacity = 0.35
            faint.stroke(path, with: .color(Theme.pendingStripe), lineWidth: 7)
        }

        func resolve(_ text: Text, _ style: Font.TextStyle, _ weight: Font.Weight? = nil, digits: Bool = false,
                     color: Color) -> GraphicsContext.ResolvedText {
            context.resolve(text.font(.app(style, scale: scale, weight: weight, monospacedDigit: digits)).foregroundStyle(color))
        }

        /// Draws one line from `x`, cut off with „…“ at `limit`; returns where it ends.
        @discardableResult
        func draw(_ text: GraphicsContext.ResolvedText, x: CGFloat, y: CGFloat, limit: CGFloat) -> CGFloat {
            let ideal = text.measure(in: CGSize(width: CGFloat.infinity, height: .infinity))
            let width = min(ideal.width, limit - x)
            guard width > 0 else { return x }
            context.draw(text, in: CGRect(x: x, y: y - ideal.height / 2, width: width, height: ideal.height))
            return x + width
        }
    }

    private var inset: CGFloat { ViewLayout.streamRowInset }
    private var signetX: CGFloat { inset + BookingLedgerColumns.statusSlotWidth * scale + BookingLedgerColumns.statusGap }

    private func drawStatusAndSignet(_ row: inout Pen, logo: (image: Image, pixels: Int)?) {
        if booking.checked {
            row.draw(row.resolve(Text(Image(systemName: "checkmark.circle")), .caption, .semibold, color: Theme.inflow),
                     x: inset, y: row.middle, limit: signetX)
        } else {
            row.context.fill(Path(ellipseIn: CGRect(x: inset, y: row.middle - 4 * scale, width: 8 * scale, height: 8 * scale)),
                             with: .color(Theme.accent))
        }
        // as `MerchantSignet` draws it, without waiting for a logo
        let merchant = booking.merchant, side = 32 * scale
        let tile = CGRect(x: signetX, y: row.middle - side / 2, width: side, height: side)
        let shape = Path(roundedRect: tile, cornerRadius: side * 0.22, style: .continuous)
        let brand = Color(hex: merchant.colorHex)
        var pen = row.context
        if booking.isPending { pen.opacity = 0.7 }
        func center(_ text: Text, _ size: CGFloat, _ weight: Font.Weight, _ color: Color) {
            pen.draw(text.font(.system(size: side * size, weight: weight)).foregroundStyle(color),
                     at: CGPoint(x: tile.midX, y: tile.midY))
        }
        let byHand = merchant.domainSource == "override"
        let sharp = logo.flatMap { $0.pixels >= 48 || byHand ? $0.image : nil }
        if merchant.isPerson && (!byHand || sharp == nil) {
            pen.fill(Path(ellipseIn: tile), with: .color(Theme.personFill))
            center(Text(verbatim: merchant.monogram), 0.36, .semibold, Theme.personText)
            return
        }
        if let image = sharp ?? (merchant.svgPath.isEmpty && (byHand || merchant.domainSource == "dictionary") ? logo?.image : nil) {
            pen.fill(shape, with: .color(.white))
            pen.draw(image, in: tile.insetBy(dx: side * (sharp == nil ? 0.2 : 0.14), dy: side * (sharp == nil ? 0.2 : 0.14)))
        } else if !merchant.svgPath.isEmpty {
            pen.fill(shape, with: .color(brand.opacity(0.09)))
            pen.fill(SVGPathShape(d: merchant.svgPath).path(in: tile.insetBy(dx: side * 0.2, dy: side * 0.2)),
                     with: .color(.readable(hex: merchant.colorHex)))
        } else if !merchant.known && (merchant.sfSymbol == "chart.line.uptrend.xyaxis" || !booking.categorySymbol.isEmpty) {
            let chart = merchant.sfSymbol == "chart.line.uptrend.xyaxis"
            pen.fill(shape, with: .color(chart ? brand.opacity(0.09) : Theme.neutralTile))
            center(Text(Image(systemName: chart ? merchant.sfSymbol : booking.categorySymbol)), 0.42, .medium,
                   chart ? .readable(hex: merchant.colorHex) : Theme.secondary)
        } else {
            pen.fill(shape, with: .color(brand.opacity(0.10)))
            center(Text(verbatim: merchant.monogram), merchant.monogram.count > 2 ? 0.30 : 0.40, .bold, .readable(hex: merchant.colorHex))
        }
        if booking.isPending {
            row.context.stroke(shape, with: .color(Theme.secondary), style: StrokeStyle(lineWidth: 1.5, dash: [3, 3]))
        }
        let edge = Path(roundedRect: tile.insetBy(dx: 0.5, dy: 0.5), cornerRadius: side * 0.22, style: .continuous)
        pen.stroke(edge, with: .color(sharp == nil ? brand.opacity(0.16) : Theme.border), lineWidth: 1)
    }

    private func drawAmount(_ row: inout Pen, order: AmazonOrderRef?) {
        let cents = booking.shownCents ?? booking.amountCents
        let currency = booking.currency.isEmpty ? "EUR" : booking.currency.uppercased()
        let amount = row.resolve(Text(verbatim: Money.signed(cents, currency: currency)), .body, .semibold, digits: true,
                                 color: order.map { $0.isRefund ? Theme.inflow : Theme.charge }
                                    ?? (cents == 0 ? Theme.outflow : negativeStyle.ink(cents)))
        let size = amount.measure(in: CGSize(width: CGFloat.infinity, height: .infinity))
        let right = row.size.width - inset
        row.context.draw(amount, at: CGPoint(x: right, y: row.middle - (1 + 16 * scale) / 2), anchor: .trailing)
        if booking.isPending {
            let clock = row.resolve(Text(Image(systemName: "clock")), .caption, .semibold, color: Theme.warning)
            row.context.draw(clock, at: CGPoint(x: right - 7 * scale, y: row.middle + (size.height + 1) / 2))
        }
    }

    private func drawText(_ row: inout Pen, marker: (symbol: String, label: String, color: Color)?, uncategorized: String,
                          order: AmazonOrderRef?) {
        let columns = BookingLedgerColumns(width: width, scale: scale)
        let left = signetX + 32 * scale + 12
        let limit = row.size.width - inset - BookingAmountColumn.width * scale - 12
        var y = row.middle - row.lineOffset
        var x = row.draw(row.resolve(Text(verbatim: name), .body, .semibold, color: Theme.text), x: left, y: y, limit: limit)
        if booking.documentCount > 0 {
            x = row.draw(row.resolve(Text(Image(systemName: "paperclip")), .caption2, .semibold, color: Theme.secondary), x: x + 6, y: y, limit: limit)
        }
        if let marker {
            let icon = row.resolve(Text(Image(systemName: marker.symbol)), .caption, .semibold, color: marker.color)
            let label = row.resolve(Text(verbatim: marker.label), .subheadline, .medium, color: marker.color)
            let free = CGSize(width: CGFloat.infinity, height: .infinity)
            let iconSize = icon.measure(in: free), labelSize = label.measure(in: free)
            let full = CGSize(width: 16 + iconSize.width + labelSize.width, height: max(iconSize.height, labelSize.height) + 3)
            if x + 6 + full.width <= limit {
                row.context.fill(Path(roundedRect: CGRect(x: x + 6, y: y - full.height / 2, width: full.width, height: full.height),
                                      cornerRadius: full.height / 2), with: .color(marker.color.opacity(0.12)))
                row.draw(label, x: row.draw(icon, x: x + 12, y: y, limit: limit) + 4, y: y, limit: limit)
            } else {
                row.draw(icon, x: x + 6, y: y, limit: limit)
            }
        }
        y = row.middle + row.lineOffset
        x = left
        let showsCategory = ViewLayout.showsCategoryChip(enabled: showsCategoryChips, hiddenAccounts: hiddenCategoryChipAccounts,
                                                         accountID: booking.accountId)
        if showsCategory {
            let split = booking.splitCount > 0
            let none = booking.categoryName.isEmpty && !split
            let ink = split ? Theme.secondary : none ? Theme.warning : Color.readable(hex: booking.categoryColorHex)
            let symbol = split ? "arrow.triangle.branch" : none ? "questionmark.folder"
                : booking.categorySymbol.isEmpty ? SymbolCatalog.defaultCategorySymbol : booking.categorySymbol
            row.context.draw(row.resolve(Text(Image(systemName: symbol)), .caption, color: ink), at: CGPoint(x: x + columns.iconWidth / 2, y: y))
            let end = columns.standardCategoryWidth.map { left + $0 } ?? limit
            let chevron = row.resolve(Text(Image(systemName: "chevron.down")), .caption2, color: ink)
            x = row.draw(row.resolve(Text(verbatim: split ? "\(String(localized: "Aufgeteilt")) (\(booking.splitCount))"
                                                    : none ? uncategorized : booking.categoryName), .callout, .medium, color: ink),
                         x: x + columns.iconWidth + 3, y: y, limit: end - 14 * scale)
            if !split { row.draw(chevron, x: x + 3, y: y, limit: end) }
            guard !columns.stacksCategory else { return }
            x = end + columns.gap
        }
        let purpose = order.map { $0.items.isEmpty ? "#\($0.code)" : "\($0.items) · #\($0.code)" }
            ?? BookingDensity.standard.purpose(for: booking)
        if !purpose.isEmpty {
            x = row.draw(row.resolve(Text(verbatim: purpose), .callout, color: Theme.secondary), x: x, y: y, limit: limit) + 6
        }
        for tag in booking.tags.prefix(2) {
            let text = row.resolve(Text(verbatim: "#\(tag.name)"), .caption2, .medium, color: Theme.secondary)
            let size = text.measure(in: CGSize(width: CGFloat.infinity, height: .infinity))
            let pill = CGRect(x: x, y: y - size.height / 2 - 2, width: min(size.width, 110 * scale) + 12, height: size.height + 4)
            guard pill.maxX <= limit else { break }
            row.context.fill(Path(roundedRect: pill, cornerRadius: 5, style: .continuous), with: .color(BookingTagPills.pillFill))
            row.draw(text, x: x + 6, y: y, limit: pill.maxX - 6)
            x = pill.maxX + 4
        }
    }
}
#endif
