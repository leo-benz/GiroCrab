#if os(macOS)
import SwiftUI

/// Keeps the booking list built while another view (Vermögen, Budget, Geplant …) fills the column: building
/// it again held the main thread some 60 to 90 ms longer on the way back. This pays off only because the hidden
/// list has nothing to update: it reads `AppModel.listSelection`, not the selection of the other view.
///
/// Only the list is kept, and only once it was shown: a depot or Sachwerte view, or the next vault
/// (new main view), starts without it.
struct BookingColumnKeeper<List: View, Other: View>: View {
    let column: MainColumn
    /// The column shows the booking list itself (`.bookings` also covers depots and Sachwerte).
    let showsList: Bool
    @ViewBuilder let list: List
    @ViewBuilder let other: Other
    @State private var memory = Memory()

    private final class Memory { var hasList = false }

    var body: some View {
        // not observed: it follows the two inputs, which run this body
        let _ = (memory.hasList = column == .bookings ? showsList : memory.hasList)
        ZStack {
            if memory.hasList {
                ParkedLayout(parked: !showsList) { list }
                    .opacity(showsList ? 1 : 0)
                    .allowsHitTesting(showsList)
                    .accessibilityHidden(!showsList)
            }
            if !showsList { other }
        }
    }
}

/// Fills the space it is given; while parked, its content keeps the size it had. Without the inspector the
/// column is wider, and the hidden list would be laid out for that width and again on the way back.
private struct ParkedLayout: Layout {
    let parked: Bool

    struct Cache { var shown: CGSize? }
    func makeCache(subviews: Subviews) -> Cache { Cache() }
    /// The default starts over with a new cache.
    func updateCache(_ cache: inout Cache, subviews: Subviews) {}

    func sizeThatFits(proposal: ProposedViewSize, subviews: Subviews, cache: inout Cache) -> CGSize {
        proposal.replacingUnspecifiedDimensions()
    }

    func placeSubviews(in bounds: CGRect, proposal: ProposedViewSize, subviews: Subviews, cache: inout Cache) {
        if !parked { cache.shown = bounds.size }
        let size = cache.shown ?? bounds.size
        for subview in subviews { subview.place(at: bounds.origin, proposal: ProposedViewSize(size)) }
    }
}

/// The parked list gives up the keyboard and takes it back when it is shown again, as a new one does in `onAppear`.
struct ParkedListFocus: ViewModifier {
    @Environment(AppModel.self) private var model
    let focused: FocusState<Bool>.Binding

    func body(content: Content) -> some View {
        content.onChange(of: model.mainColumn) { _, column in
            if column != .bookings {
                // only its own focus: the sidebar may be about to take it
                if focused.wrappedValue { focused.wrappedValue = false }
            } else if model.listMayTakeFocusOnAppear {
                focused.wrappedValue = true
            }
        }
    }
}
#endif
