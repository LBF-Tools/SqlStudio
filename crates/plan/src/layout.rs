//! Where the operators go: the root at the left, and what it reads from to its
//! right, as SSMS draws it.

use crate::Node;

/// A grid of cells. How large a cell is, is up to whoever draws it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Layout {
    /// Column and row of each node.
    pub cells: Vec<(u32, u32)>,
    pub columns: u32,
    pub rows: u32,
}

impl Layout {
    pub(crate) fn new(nodes: &[Node]) -> Self {
        let mut l = Self::default();
        for (i, n) in nodes.iter().enumerate() {
            let cell = match n.parent {
                None => (0, if i == 0 { 0 } else { l.rows }),
                // The first child continues the row of its parent. Others start
                // below everything so far, which is below their older siblings.
                Some(p) => (l.cells[p].0 + 1, if nodes[p].children.first() == Some(&i) { l.cells[p].1 } else { l.rows }),
            };
            l.cells.push(cell);
            l.columns = l.columns.max(cell.0 + 1);
            l.rows = l.rows.max(cell.1 + 1);
        }
        l
    }
}
