import SwiftUI

/// Its views in one row when they fit at their ideal width, else below each other (leading). For the
/// same controls in both arrangements: `ViewThatFits` builds every control once per arrangement and
/// measures all of them on each layout pass, which made „Belege & Postbox“ take over a second to open.
struct RowOrColumn: Layout {
    var spacing: CGFloat = 8
    var lineSpacing: CGFloat = 8

    /// Ideal sizes, measured once per change of the views.
    func makeCache(subviews: Subviews) -> [CGSize] { subviews.map { $0.sizeThatFits(.unspecified) } }
    func updateCache(_ cache: inout [CGSize], subviews: Subviews) { cache = makeCache(subviews: subviews) }

    static func rowWidth(_ sizes: [CGSize], spacing: CGFloat) -> CGFloat {
        sizes.reduce(0) { $0 + $1.width } + spacing * CGFloat(max(0, sizes.count - 1))
    }

    private func fitsRow(_ sizes: [CGSize], width: CGFloat?) -> Bool {
        // the placed width can be a rounding step below the measured one
        Self.rowWidth(sizes, spacing: spacing) <= (width ?? .infinity) + 0.5
    }

    private func columnSizes(_ subviews: Subviews, width: CGFloat?) -> [CGSize] {
        subviews.map { $0.sizeThatFits(ProposedViewSize(width: width, height: nil)) }
    }

    func sizeThatFits(proposal: ProposedViewSize, subviews: Subviews, cache: inout [CGSize]) -> CGSize {
        if fitsRow(cache, width: proposal.width) {
            return CGSize(width: Self.rowWidth(cache, spacing: spacing), height: cache.map(\.height).max() ?? 0)
        }
        let sizes = columnSizes(subviews, width: proposal.width)
        return CGSize(width: sizes.map(\.width).max() ?? 0,
                      height: sizes.reduce(0) { $0 + $1.height } + lineSpacing * CGFloat(max(0, sizes.count - 1)))
    }

    func placeSubviews(in bounds: CGRect, proposal: ProposedViewSize, subviews: Subviews, cache: inout [CGSize]) {
        if fitsRow(cache, width: bounds.width) {
            var x = bounds.minX
            for (view, size) in zip(subviews, cache) {
                view.place(at: CGPoint(x: x, y: bounds.midY), anchor: .leading, proposal: ProposedViewSize(size))
                x += size.width + spacing
            }
        } else {
            var y = bounds.minY
            for (view, size) in zip(subviews, columnSizes(subviews, width: bounds.width)) {
                view.place(at: CGPoint(x: bounds.minX, y: y), proposal: ProposedViewSize(size))
                y += size.height + lineSpacing
            }
        }
    }
}
