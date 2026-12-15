//! Where the pages are: one column with a constant gap between pages.

use kokodoc_engine::pages::PageTable;

/// Distance between pages on screen, independent of the zoom.
pub const GAP: f64 = 14.0;

#[derive(Clone, Debug, Default)]
pub struct Column {
    /// Sum of the heights of all pages before each page, in points; one extra entry for the total.
    tops: Vec<f64>,
    /// Widest page in points.
    pub width: f32,
}

impl Column {
    pub fn new(pages: &PageTable) -> Self {
        let mut tops = Vec::with_capacity(pages.len() + 1);
        let (mut y, mut width) = (0.0f64, 1.0f32);
        for page in &pages.entries {
            tops.push(y);
            y += f64::from(page.height);
            width = width.max(page.width);
        }
        tops.push(y);
        Self { tops, width }
    }

    pub fn len(&self) -> usize {
        self.tops.len().saturating_sub(1)
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Distance from the top of the column to the top of a page, in screen units. `zoom` is screen units
    /// per point.
    pub fn top(&self, page: usize, zoom: f32) -> f64 {
        self.tops.get(page).copied().unwrap_or(0.0) * f64::from(zoom) + (page as f64 + 1.0) * GAP
    }

    pub fn height(&self, zoom: f32) -> f64 {
        self.top(self.len(), zoom)
    }

    /// The page at a vertical position; positions in a gap belong to the page above.
    pub fn page_at(&self, y: f64, zoom: f32) -> usize {
        let (mut low, mut high) = (0, self.len());
        while low + 1 < high {
            let middle = (low + high) / 2;
            if self.top(middle, zoom) <= y { low = middle } else { high = middle }
        }
        low
    }

    /// Range of pages that overlap the strip from `y0` to `y1`.
    pub fn visible(&self, y0: f64, y1: f64, zoom: f32) -> std::ops::Range<usize> {
        if self.is_empty() {
            return 0..0;
        }
        self.page_at(y0, zoom)..self.page_at(y1, zoom) + 1
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use kokodoc_engine::pages::PageEntry;
    use kokodoc_engine::pdf::PageInfo;

    fn pages(heights: &[f32]) -> PageTable {
        let entries =
            heights.iter().map(|&h| PageEntry::new(&PageInfo { width: 500.0, height: h, ..Default::default() }));
        PageTable { entries: entries.collect() }
    }

    #[test]
    fn pages_are_found_by_position() {
        let column = Column::new(&pages(&[100.0, 200.0, 50.0]));
        assert_eq!(column.top(0, 2.0), GAP);
        assert_eq!(column.top(1, 2.0), 200.0 + 2.0 * GAP);
        assert_eq!(column.height(2.0), 700.0 + 4.0 * GAP);
        assert_eq!(column.page_at(0.0, 2.0), 0);
        assert_eq!(column.page_at(column.top(1, 2.0), 2.0), 1);
        assert_eq!(column.page_at(column.top(1, 2.0) - 1.0, 2.0), 0, "the gap belongs to the page above");
        assert_eq!(column.page_at(1e9, 2.0), 2);
        assert_eq!(column.visible(0.0, 250.0, 2.0), 0..2);
        assert_eq!(Column::new(&PageTable::default()).visible(0.0, 100.0, 1.0), 0..0);
    }

    #[test]
    fn positions_stay_exact_in_huge_documents() {
        let column = Column::new(&pages(&vec![842.0; 200_000]));
        let top = column.top(199_999, 64.0);
        assert_eq!(column.page_at(top, 64.0), 199_999);
        assert_eq!(column.page_at(top - 0.5, 64.0), 199_998);
    }
}
