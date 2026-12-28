import Foundation
import GiroCrabCore

extension AppModel {
    // MARK: - Amazon orders and their charges

    func openAmazonLinks() {
        amazonLinkPlan = nil
        amazonLinksPin = nil
        showAmazonLinks = true
        refreshAmazonLinks()
    }

    /// After a fetch whose login window is gone: only when there is something to decide.
    func openAmazonLinksIfDue() {
        guard amazonLinksDue else { return }
        amazonLinksDue = false
        guard let pin = pinVault() else { return }
        Task { @MainActor in
            guard let plan = try? await pin.run({ try $0.amazonLinkPlan() }), isCurrent(pin),
                  !plan.matches.isEmpty else { return }
            amazonLinkPlan = plan
            amazonLinksPin = pin
            showAmazonLinks = true
        }
    }

    func refreshAmazonLinks() {
        guard let pin = pinVault() else { closeAmazonLinks(); return }
        Task { @MainActor in
            do {
                let plan = try await pin.run { try $0.amazonLinkPlan() }
                guard isCurrent(pin) else { return }
                amazonLinkPlan = plan
                amazonLinksPin = pin
            } catch {
                if isCurrent(pin) { errorMessage = describe(error) }
            }
        }
    }

    /// Clears the plan and closes the sheet (vault locked or switched).
    func closeAmazonLinks() {
        amazonLinkPlan = nil
        amazonLinksPin = nil
        amazonLinksDue = false
        showAmazonLinks = false
    }

    func applyAmazonLinks(_ ids: [Int64]) {
        changeAmazonLinks { _ = try $0.applyAmazonLinks(bookingIds: ids) }
    }

    func linkAmazonCharge(_ id: Int64, to orders: [String]) {
        changeAmazonLinks { try $0.linkAmazonCharge(bookingId: id, orders: orders) }
    }

    func unlinkAmazonCharge(_ id: Int64) {
        changeAmazonLinks { try $0.unlinkAmazonCharge(bookingId: id) }
    }

    /// Booking ids of the plan only reach the vault it was read from.
    private func changeAmazonLinks(_ work: @escaping @Sendable (Vault) throws -> Void) {
        guard !amazonLinksBusy else { return }
        guard let pin = amazonLinksPin, isCurrent(pin) else { closeAmazonLinks(); return }
        amazonLinksBusy = true
        Task { @MainActor in
            defer { amazonLinksBusy = false }
            do {
                try await pin.run(work)
            } catch {
                if isCurrent(pin) { errorMessage = describe(error) }
            }
            guard isCurrent(pin) else { return }
            refreshAmazonLinks()
            reloadAllInBackground()
            refreshSelectedBookingHistory()
        }
    }
}
