import SwiftUI
import GiroCrabCore

/// „Budget“: envelope budgeting. The money on the chosen accounts is assigned to categories month by
/// month; what is left in a category moves on. As many months side by side as fit.
/// Design page: `docs/BUDGET_UI.md`.
struct BudgetView: View {
    @Environment(AppModel.self) private var model
    @Environment(\.textScale) private var textScale
    @AppStorage("budget.collapsed") private var collapsedRaw = ""
    @State private var month = BudgetMonth.current()
    @State private var fit = BudgetLayout.Fit(months: 1, stacked: false)
    @State private var state: AppModel.EnvelopeState?
    /// Bumped after every edit: the months are computed anew.
    @State private var revision = 0
    @State private var showSettings = false
    @FocusState private var focus: BudgetCell?

    private var token: String {
        "\(month.year)-\(month.month)#\(fit.months)#\(revision)#\(model.totalsVersion)#\(model.bookings.count)#"
            + model.categories.map { "\($0.id):\($0.parentId ?? 0):\($0.name):\($0.totalCents):\($0.effectiveRole)" }.joined(separator: ",")
    }

    private var collapsed: Set<Int64> { Set(collapsedRaw.split(separator: ",").compactMap { Int64($0) }) }

    var body: some View {
        content
            .frame(maxWidth: .infinity, maxHeight: .infinity)
            // both from one measurement: two of them can end up with values of different widths
            .onGeometryChange(for: BudgetLayout.Fit.self) {
                BudgetLayout.fit(width: $0.size.width, textScale: textScale)
            } action: { fit = $0 }
            .safeAreaInset(edge: .top, spacing: 0) { band }
            .background(Theme.canvas)
            .task(id: token) {
                if let loaded = await model.envelopeState(from: month, count: fit.months) { state = loaded }
            }
            .capturableSheet(isPresented: $showSettings) {
                BudgetSettingsSheet(model: model, current: state?.settings) { revision += 1 }.environment(model)
            }
    }

    private var band: some View {
        let first = state?.months.first
        let cents = first?.toBudgetCents ?? 0
        return PlainViewBand(title: Text("Budget"),
                             value: first.map { Text(Money.format($0.toBudgetCents)) },
                             caption: first.map { m in
                                 let name = BudgetMonth(m).title
                                 return cents < 0 ? Text("Zu viel verteilt · \(name)") : Text("Noch zu verteilen · \(name)")
                             })
    }

    @ViewBuilder private var content: some View {
        if let state {
            if state.settings == nil {
                ContentUnavailableView {
                    Label("Noch kein Budget", systemImage: "tray.2")
                } description: {
                    Text("Verteilen Sie das Geld auf Ihren Konten auf Kategorien. Was am Monatsende übrig ist, steht im nächsten Monat weiter bereit.")
                } actions: {
                    Button("Budget einrichten …") { showSettings = true }.buttonStyle(.borderedProminent)
                }
            } else {
                VStack(spacing: 0) {
                    controls(state)
                    Divider()
                    table(state.months)
                }
            }
        } else {
            ProgressView().controlSize(.small)
        }
    }

    // MARK: controls

    private func controls(_ state: AppModel.EnvelopeState) -> some View {
        let shown = state.months.first.map { BudgetMonth($0) } ?? month
        let start = state.settings.map { BudgetMonth(year: Int($0.startYear), month: Int($0.startMonth)) }
        return HStack(spacing: 8) {
            Button { show(shown.adding(-1)) } label: { Image(systemName: "chevron.left") }
                .disabled(start.map { shown <= $0 } ?? false)
                .help("Vorheriger Monat").accessibilityLabel("Vorheriger Monat")
            Button("Heute") { show(.current()) }.disabled(shown == .current())
            Button { show(shown.adding(1)) } label: { Image(systemName: "chevron.right") }
                .help("Nächster Monat").accessibilityLabel("Nächster Monat")
            Spacer()
            Button("Budget-Einstellungen …", systemImage: "gearshape") { showSettings = true }
                .labelStyle(.iconOnly).help("Budget-Einstellungen …")
        }
        .padding(.horizontal, ViewLayout.sectionInset)
        .padding(.vertical, ViewLayout.sectionPadding)
    }

    private func show(_ target: BudgetMonth) {
        focus = nil // an amount being typed belongs to the month that is left
        month = target
    }

    // MARK: table

    private func table(_ months: [EnvelopeMonth]) -> some View {
        let all = BudgetLine.lines(months)
        let lines = BudgetLine.visible(all, collapsed: collapsed)
        return ScrollViewReader { proxy in
            ScrollView {
                LazyVStack(spacing: 0, pinnedViews: .sectionHeaders) {
                    overview(months)
                    Section {
                        ForEach(lines) { line in
                            row(line, months: months, lines: lines, proxy: proxy)
                            Divider().padding(.leading, ViewLayout.sectionInset)
                        }
                    } header: {
                        columnTitles(months)
                    }
                }
                .padding(.bottom, 16)
            }
        }
    }

    private func overview(_ months: [EnvelopeMonth]) -> some View {
        BudgetColumns(count: months.count, stacked: fit.stacked, alignment: .top) {
            Color.clear.frame(height: 0) // takes the width of the names
        } column: { i in
            BudgetMonthOverview(month: months[i])
        }
        .padding(.vertical, 12)
    }

    private func columnTitles(_ months: [EnvelopeMonth]) -> some View {
        VStack(spacing: 0) {
            Divider()
            BudgetColumns(count: months.count, stacked: fit.stacked) {
                if fit.stacked {
                    Color.clear.frame(height: 0)
                } else {
                    Text("Kategorie").appFont(.caption).foregroundStyle(Theme.secondary)
                }
            } column: { i in
                let m = months[i]
                HStack(spacing: 0) {
                    total("Budgetiert", m.budgetedCents)
                    total("Ausgegeben", m.activityCents)
                    total("Rest", m.balanceCents)
                }
            }
            .padding(.vertical, 6)
            Divider()
        }
        .background(Theme.canvas)
    }

    private func total(_ title: LocalizedStringKey, _ cents: Int64) -> some View {
        VStack(alignment: .trailing, spacing: 1) {
            Text(title).appFont(.caption).foregroundStyle(Theme.secondary)
            Text(Money.plain(cents)).appFont(.callout, weight: .semibold, monospacedDigit: true)
                .foregroundStyle(cents < 0 && title == "Rest" ? Theme.negative : Theme.text)
                .fixedSize().sensitive(.amounts)
        }
        .frame(width: BudgetLayout.amountWidth * textScale, alignment: .trailing)
        .accessibilityElement(children: .combine)
    }

    private func row(_ line: BudgetLine, months: [EnvelopeMonth], lines: [BudgetLine], proxy: ScrollViewProxy) -> some View {
        BudgetColumns(count: months.count, stacked: fit.stacked) {
            name(line)
        } column: { i in
            let m = BudgetMonth(months[i])
            let cell = line.cells[i]
            HStack(spacing: 0) {
                if line.isGroup {
                    amount(cell?.budgetedCents ?? 0)
                } else {
                    BudgetAmountField(cents: cell?.budgetedCents ?? 0, label: line.name,
                                      cell: BudgetCell(line: line.id, month: m), focus: $focus) { cents in
                        model.setEnvelopeAmount(cents, for: line.categoryID, in: m)
                        revision += 1
                    } next: {
                        advance(from: line, in: m, lines: lines, proxy: proxy)
                    }
                    .frame(width: BudgetLayout.amountWidth * textScale)
                }
                Button { model.showBudgetBookings(categoryID: line.categoryID, year: m.year, month: m.month) } label: {
                    amount(cell?.activityCents ?? 0).contentShape(Rectangle())
                }
                .buttonStyle(.plain)
                .help("Buchungen der Kategorie in diesem Monat anzeigen")
                balance(line, cell, m)
            }
        }
        .padding(.vertical, 3)
        .frame(minHeight: 28 * textScale)
        .id(line.id)
    }

    private func name(_ line: BudgetLine) -> some View {
        HStack(spacing: DisclosureChevron.gap) {
            if line.isGroup {
                Button { toggle(line.categoryID) } label: {
                    HStack(spacing: DisclosureChevron.gap) {
                        DisclosureChevron(open: !collapsed.contains(line.categoryID)).foregroundStyle(Theme.secondary)
                        label(line)
                    }
                    .contentShape(Rectangle())
                }
                .buttonStyle(.plain)
                .accessibilityValue(collapsed.contains(line.categoryID) ? "Eingeklappt" : "Ausgeklappt")
            } else {
                Color.clear.frame(width: DisclosureChevron.leadingSlotWidth, height: 1)
                label(line)
            }
        }
        .padding(.leading, CGFloat(line.depth) * DisclosureChevron.indentStep)
    }

    private func label(_ line: BudgetLine) -> some View {
        HStack(spacing: 6) {
            Image(systemName: line.symbol).foregroundStyle(Color.readable(hex: line.colorHex))
                .frame(width: 18).accessibilityHidden(true)
            VStack(alignment: .leading, spacing: 0) {
                Text(line.name).appFont(.callout, weight: line.isGroup ? .semibold : .regular)
                    .foregroundStyle(Theme.text).lineLimit(1).truncationMode(.tail).sensitive(.categoryNames)
                if line.isDirect {
                    Text("Direkt in dieser Kategorie").appFont(.caption).foregroundStyle(Theme.secondary).lineLimit(1)
                }
            }
        }
        .help(line.name)
    }

    private func amount(_ cents: Int64) -> some View {
        Text(Money.plain(cents)).appFont(.callout, monospacedDigit: true)
            .foregroundStyle(cents == 0 ? Theme.tertiary : Theme.text)
            .fixedSize().sensitive(.amounts)
            .frame(width: BudgetLayout.amountWidth * textScale, alignment: .trailing)
    }

    private func balance(_ line: BudgetLine, _ cell: EnvelopeRow?, _ m: BudgetMonth) -> some View {
        let cents = cell?.balanceCents ?? 0
        let rolls = cell?.rollsOverspending ?? false
        return HStack(spacing: 3) {
            if rolls {
                Image(systemName: "arrow.turn.down.right").appFont(.caption).foregroundStyle(Theme.secondary)
                    .help("Überziehung bleibt in dieser Kategorie")
                    .accessibilityLabel("Überziehung bleibt in dieser Kategorie")
            }
            Text(Money.plain(cents))
                .appFont(.callout, weight: cents == 0 ? .regular : .semibold, monospacedDigit: true)
                .foregroundStyle(cents == 0 ? Theme.tertiary : cents < 0 ? Theme.negative : Theme.text)
                .fixedSize().sensitive(.amounts)
        }
        .frame(width: BudgetLayout.amountWidth * textScale, alignment: .trailing)
        .contentShape(Rectangle())
        .contextMenu {
            if !line.isGroup {
                Toggle("Überziehung in der Kategorie behalten", isOn: Binding(get: { rolls }, set: {
                    model.setEnvelopeRollover($0, for: line.categoryID, in: m)
                    revision += 1
                }))
            }
            Button("Buchungen anzeigen", systemImage: "list.bullet") {
                model.showBudgetBookings(categoryID: line.categoryID, year: m.year, month: m.month)
            }
        }
    }

    private func toggle(_ id: Int64) {
        var ids = collapsed
        if ids.remove(id) == nil { ids.insert(id) }
        collapsedRaw = ids.sorted().map(String.init).joined(separator: ",")
    }

    /// Return moves to the next envelope of the same month, like in a spreadsheet.
    private func advance(from line: BudgetLine, in month: BudgetMonth, lines: [BudgetLine], proxy: ScrollViewProxy) {
        guard let at = lines.firstIndex(where: { $0.id == line.id }),
              let next = lines[(at + 1)...].first(where: { !$0.isGroup }) else { focus = nil; return }
        proxy.scrollTo(next.id) // a row outside the visible part does not exist yet
        focus = BudgetCell(line: next.id, month: month)
    }
}

extension BudgetMonth {
    init(_ m: EnvelopeMonth) { self.init(year: Int(m.year), month: Int(m.month)) }
}

/// The amount field of one envelope in one month.
struct BudgetCell: Hashable {
    let line: BudgetLine.ID
    let month: BudgetMonth
}

enum BudgetLayout {
    static let nameWidth: CGFloat = 170
    static let amountWidth: CGFloat = 88
    static let monthGap: CGFloat = 20

    struct Fit: Equatable, Sendable {
        /// Months side by side.
        let months: Int
        /// Too narrow for names beside the amounts (iPhone): each name gets a line of its own.
        let stacked: Bool
    }

    static func fit(width: CGFloat, textScale: CGFloat) -> Fit {
        let month = 3 * amountWidth * textScale + monthGap
        let room = width - 2 * ViewLayout.sectionInset - nameWidth * textScale
        return Fit(months: min(max(Int(room / month), 1), 3), stacked: room < month)
    }
}

/// The name column, then one column per month.
private struct BudgetColumns<Name: View, Column: View>: View {
    @Environment(\.textScale) private var textScale
    let count: Int
    let stacked: Bool
    var alignment: VerticalAlignment = .center
    @ViewBuilder let name: Name
    @ViewBuilder let column: (Int) -> Column

    var body: some View {
        let layout = stacked ? AnyLayout(VStackLayout(alignment: .trailing, spacing: 2))
            : AnyLayout(HStackLayout(alignment: alignment, spacing: BudgetLayout.monthGap))
        layout {
            name.frame(maxWidth: .infinity, alignment: .leading)
            ForEach(0..<count, id: \.self) { i in
                column(i).frame(width: 3 * BudgetLayout.amountWidth * textScale, alignment: .trailing)
            }
        }
        .padding(.horizontal, ViewLayout.sectionInset)
    }
}

/// One row of the table with its figures in every month shown.
struct BudgetLine: Identifiable {
    struct ID: Hashable {
        let category: Int64
        let isGroup: Bool
    }

    let id: ID
    let name: String
    let symbol: String
    let colorHex: String
    let depth: Int
    /// What is booked or assigned in a group itself, outside its sub-categories.
    let isDirect: Bool
    /// Per month; `nil` = nothing there (a direct row exists only in months with an amount).
    let cells: [EnvelopeRow?]

    var categoryID: Int64 { id.category }
    var isGroup: Bool { id.isGroup }

    static func lines(_ months: [EnvelopeMonth]) -> [BudgetLine] {
        guard let first = months.first else { return [] }
        let byMonth = months.map { m in
            Dictionary(m.rows.map { (ID(category: $0.categoryId, isGroup: $0.isGroup), $0) }, uniquingKeysWith: { a, _ in a })
        }
        func line(_ id: ID, isDirect: Bool = false) -> BudgetLine? {
            let cells = byMonth.map { $0[id] }
            guard let any = cells.compactMap({ $0 }).first else { return nil }
            return BudgetLine(id: id, name: any.name, symbol: any.sfSymbol, colorHex: any.colorHex,
                              depth: Int(any.depth), isDirect: isDirect, cells: cells)
        }
        let groups = Set(first.rows.filter(\.isGroup).map(\.categoryId))
        return first.rows.flatMap { row -> [BudgetLine] in
            if row.isGroup {
                return [line(ID(category: row.categoryId, isGroup: true)),
                        line(ID(category: row.categoryId, isGroup: false), isDirect: true)].compactMap { $0 }
            }
            // the direct row of a group came with the group, for all months at once
            return groups.contains(row.categoryId) ? [] : [line(ID(category: row.categoryId, isGroup: false))].compactMap { $0 }
        }
    }

    /// Without the rows below a collapsed group.
    static func visible(_ lines: [BudgetLine], collapsed: Set<Int64>) -> [BudgetLine] {
        var hiddenBelow: Int?
        return lines.filter { line in
            if let depth = hiddenBelow {
                if line.depth > depth { return false }
                hiddenBelow = nil
            }
            if line.isGroup, collapsed.contains(line.categoryID) { hiddenBelow = line.depth }
            return true
        }
    }
}

/// How the money to assign in a month comes about.
private struct BudgetMonthOverview: View {
    let month: EnvelopeMonth

    var body: some View {
        let previous = BudgetMonth(month).adding(-1).title
        VStack(alignment: .trailing, spacing: 3) {
            Text(BudgetMonth(month).title).appFont(.title3, weight: .semibold).foregroundStyle(Theme.text)
                .accessibilityAddTraits(.isHeader)
                .padding(.bottom, 3)
            line("Verfügbares Geld", month.carriedCents + month.incomeCents)
            if month.overspentCents != 0 { line("Überzogen im \(previous)", month.overspentCents) }
            if month.uncategorizedCents != 0 { line("Ohne Kategorie", month.uncategorizedCents) }
            line("Budgetiert", -month.budgetedCents)
            Divider()
            HStack {
                Text(month.toBudgetCents < 0 ? "Zu viel verteilt" : "Noch zu verteilen")
                Spacer(minLength: 8)
                Text(Money.format(month.toBudgetCents)).appFont(.body, weight: .semibold, monospacedDigit: true)
                    .fixedSize().sensitive(.amounts)
            }
            .appFont(.body, weight: .semibold)
            .foregroundStyle(month.toBudgetCents < 0 ? Theme.negative : Theme.text)
            .accessibilityElement(children: .combine)
            if month.heldCents != 0 { line("Einnahmen für den nächsten Monat", month.heldCents) }
        }
    }

    private func line(_ title: LocalizedStringKey, _ cents: Int64) -> some View {
        HStack {
            Text(title).lineLimit(1)
            Spacer(minLength: 8)
            Text(Money.format(cents)).appFont(.callout, monospacedDigit: true).fixedSize().sensitive(.amounts)
        }
        .appFont(.callout).foregroundStyle(Theme.secondary)
        .accessibilityElement(children: .combine)
    }
}

/// Amount of one envelope. Saved when the field is left or with Return; a text that is no amount
/// brings the stored one back.
private struct BudgetAmountField: View {
    let cents: Int64
    let label: String
    let cell: BudgetCell
    @FocusState.Binding var focus: BudgetCell?
    let save: (Int64) -> Void
    let next: () -> Void
    @State private var text = ""

    var body: some View {
        TextField(Money.plain(0), text: $text)
            .textFieldStyle(.plain)
            .multilineTextAlignment(.trailing)
            .appFont(.callout, monospacedDigit: true)
            .foregroundStyle(Theme.text)
            .padding(.vertical, 2).padding(.leading, 4)
            .background(alignment: .bottom) {
                Rectangle().fill(focus == cell ? Theme.accent : Theme.border).frame(height: 1)
            }
            .padding(.leading, 12)
            .sensitive(.amounts)
            .focused($focus, equals: cell)
            .accessibilityLabel(Text("Budget für \(label)"))
            #if os(iOS)
            .keyboardType(.numbersAndPunctuation)
            #endif
            .onAppear { text = shown(cents) }
            .onChange(of: cents) { text = shown(cents) }
            .onChange(of: focus) { old, new in if old == cell, new != cell { commit() } }
            .onDisappear { commit() } // scrolled away or another view while typing
            .onSubmit { next() }
    }

    private func shown(_ cents: Int64) -> String { cents == 0 ? "" : Money.plain(cents) }

    private func commit() {
        let trimmed = text.trimmingCharacters(in: .whitespaces)
        let typed = trimmed.isEmpty ? 0 : Money.parseCents(trimmed)
        if let typed, typed != cents { save(typed) } else { text = shown(cents) }
    }
}
