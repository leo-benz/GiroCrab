import SwiftUI
import GiroCrabCore

/// Which charge on a bank account or card pays which Amazon order. The matches are listed
/// before anything changes; charges without a unique order wait for the user's choice.
/// Layout and behaviour: `docs/AMAZON_ZUORDNUNG_UI.md`.
struct AmazonLinksSheet: View {
    @Environment(AppModel.self) private var model
    @Environment(\.dismiss) private var dismiss
    /// Matches the user does not want.
    @State private var left: Set<Int64> = []
    @State private var showsLinked = false

    private var plan: AmazonLinkPlan? { model.amazonLinkPlan }
    private var chosen: [Int64] { (plan?.matches ?? []).map(\.bookingId).filter { !left.contains($0) } }

    var body: some View {
        VStack(spacing: 0) {
            HStack {
                Text("Amazon-Abbuchungen zuordnen").appFont(.headline)
                Spacer()
                if model.amazonLinksBusy { ProgressView().controlSize(.small) }
                Button("Fertig") { dismiss() }
                    .keyboardShortcut(.cancelAction)
            }
            .padding([.horizontal, .top], 16)
            Text("Gezählt wird jeder Kauf einmal: Hat das Bestellkonto eine Gegenbuchung, zählen die Artikel dort mit ihren Kategorien, und die Abbuchung wird zur Umbuchung. Sonst wird die Abbuchung nach den Artikeln aufgeteilt. Neue eindeutige Abbuchungen ordnet GiroCrab danach bei jedem Abruf selbst zu.")
                .appFont(.caption)
                .foregroundStyle(Theme.secondary)
                .fixedSize(horizontal: false, vertical: true)
                .frame(maxWidth: .infinity, alignment: .leading)
                .padding(.horizontal, 16)
                .padding(.vertical, 10)
            Divider()
            if let plan {
                List {
                    if !plan.hasPayments {
                        Label("Die Zahlungsübersicht von Amazon ist noch nicht gelesen. Bis dahin entscheiden Betrag und Datum.", systemImage: "info.circle")
                            .appFont(.caption).foregroundStyle(Theme.secondary)
                    }
                    Section {
                        ForEach(plan.matches, id: \.bookingId) { matchRow($0) }
                    } header: {
                        Text("Eindeutig (\(plan.matches.count))")
                    }
                    Section {
                        ForEach(plan.open, id: \.bookingId) { openRow($0) }
                    } header: {
                        Text("Offen (\(plan.open.count))")
                    }
                    if !plan.linked.isEmpty {
                        Section {
                            Toggle("Zugeordnete anzeigen", isOn: $showsLinked)
                            if showsLinked {
                                ForEach(plan.linked, id: \.bookingId) { linkedRow($0) }
                            }
                        } header: {
                            Text("Zugeordnet (\(plan.linked.count))")
                        }
                    }
                }
            } else {
                ProgressView().frame(maxWidth: .infinity, maxHeight: .infinity)
            }
            Divider()
            HStack {
                Spacer()
                Button("Zuordnen (\(chosen.count))") { model.applyAmazonLinks(chosen) }
                    .buttonStyle(.borderedProminent)
                    .disabled(chosen.isEmpty || model.amazonLinksBusy)
            }
            .padding(12)
        }
        .desktopFrame(minWidth: 640, idealWidth: 760, minHeight: 520, idealHeight: 680)
    }

    private func matchRow(_ m: AmazonLinkMatch) -> some View {
        HStack(alignment: .top, spacing: 10) {
            Toggle("Zuordnen", isOn: Binding(
                get: { !left.contains(m.bookingId) },
                set: { if $0 { left.remove(m.bookingId) } else { left.insert(m.bookingId) } }))
                .labelsHidden()
            VStack(alignment: .leading, spacing: 4) {
                head(m.bookingDate, m.accountName, m.amountCents)
                parts(m)
            }
        }
        .padding(.vertical, 3)
    }

    private func openRow(_ c: AmazonOpenCharge) -> some View {
        VStack(alignment: .leading, spacing: 6) {
            head(c.bookingDate, c.accountName, c.amountCents)
            if c.choices.isEmpty {
                Text("Keine passende Bestellung gefunden.").appFont(.caption).foregroundStyle(Theme.secondary)
            }
            ForEach(c.choices, id: \.orders) { choice in
                HStack(alignment: .top) {
                    VStack(alignment: .leading, spacing: 2) {
                        Text(day(choice.bookingDate)).appFont(.caption, weight: .semibold)
                        parts(choice)
                    }
                    Spacer()
                    Button("Zuordnen") { model.linkAmazonCharge(c.bookingId, to: choice.orders) }
                        .disabled(model.amazonLinksBusy)
                }
                .padding(.leading, 12)
            }
        }
        .padding(.vertical, 3)
    }

    private func linkedRow(_ m: AmazonLinkMatch) -> some View {
        HStack(alignment: .top) {
            VStack(alignment: .leading, spacing: 2) {
                head(m.bookingDate, m.accountName, m.amountCents)
                Text(m.parts.first?.title ?? "").appFont(.caption).foregroundStyle(Theme.secondary)
                    .lineLimit(2).sensitive()
            }
            Button("Lösen") { model.unlinkAmazonCharge(m.bookingId) }
                .disabled(model.amazonLinksBusy)
        }
        .padding(.vertical, 3)
    }

    private func head(_ date: String, _ account: String, _ cents: Int64) -> some View {
        HStack {
            Text(day(date)).appFont(.callout, monospacedDigit: true)
            Text(account).appFont(.callout).foregroundStyle(Theme.secondary).sensitive()
            Spacer()
            Text(Money.format(cents)).appFont(.callout, monospacedDigit: true).fixedSize()
                .foregroundStyle(cents < 0 ? Theme.outflow : Theme.inflow)
                .sensitive(.amounts)
        }
    }

    private func parts(_ m: AmazonLinkMatch) -> some View {
        ForEach(Array(m.parts.enumerated()), id: \.offset) { _, part in
            HStack(alignment: .firstTextBaseline, spacing: 6) {
                Text(part.title).lineLimit(1).sensitive()
                Text(category(part.categoryId)).foregroundStyle(Theme.tertiary).fixedSize().sensitive(.categoryNames)
                Spacer(minLength: 8)
                Text(Money.format(part.amountCents)).monospacedDigit().fixedSize().sensitive(.amounts)
            }
            .appFont(.caption)
            .foregroundStyle(Theme.secondary)
        }
    }

    private func category(_ id: Int64?) -> String {
        id.flatMap { id in model.categories.first { $0.id == id }?.name } ?? String(localized: "Ohne Kategorie")
    }

    private func day(_ iso: String) -> String { DateText.medium(iso) }
}
