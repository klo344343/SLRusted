//! A bounding volume hierarchy over boxes (median split on the widest centroid axis).
//!
//! `build_ordered` returns the order the items must be stored in: each leaf then covers a range
//! of the caller's own array, so the hierarchy keeps no index list. Traversal uses a fixed stack.

use crate::math::{Aabb, Vec3};

const LEAF_SIZE: usize = 8;
/// Deeper than any tree of a few million items with median splits.
const STACK: usize = 64;

#[derive(Clone, Debug)]
struct Node {
    bounds: Aabb,
    /// Leaf: first item; inner: the right child (the left one follows the node).
    first_or_right: u32,
    /// Items in a leaf, 0 for inner nodes.
    count: u32,
}

#[derive(Clone, Debug, Default)]
pub struct Bvh {
    nodes: Vec<Node>,
}

struct Stack {
    items: [u32; STACK],
    len: usize,
}

impl Stack {
    fn new() -> Self {
        Self {
            items: [0; STACK],
            len: 1,
        }
    }

    fn pop(&mut self) -> Option<usize> {
        if self.len == 0 {
            return None;
        }
        self.len -= 1;
        Some(self.items[self.len] as usize)
    }

    fn push(&mut self, n: usize) {
        if self.len < STACK {
            self.items[self.len] = n as u32;
            self.len += 1;
        }
    }
}

impl Bvh {
    /// Recompute node bounds without changing leaf order after instance bounds expand.
    pub(crate) fn refit(&mut self, boxes: &[Aabb]) {
        for i in (0..self.nodes.len()).rev() {
            let node = &self.nodes[i];
            let bounds = if node.count > 0 {
                let mut bounds = Aabb::EMPTY;
                for index in node.first_or_right..node.first_or_right + node.count {
                    if let Some(item) = boxes.get(index as usize) {
                        bounds = bounds.union(item);
                    }
                }
                bounds
            } else {
                self.nodes[i + 1]
                    .bounds
                    .union(&self.nodes[node.first_or_right as usize].bounds)
            };
            self.nodes[i].bounds = bounds;
        }
    }

    /// The hierarchy and the order to store the items in.
    pub fn build_ordered(boxes: &[Aabb]) -> (Self, Vec<u32>) {
        let mut order: Vec<u32> = (0..boxes.len() as u32).collect();
        let mut bvh = Bvh {
            nodes: Vec::with_capacity(boxes.len() * 2 / LEAF_SIZE + 1),
        };
        if !boxes.is_empty() {
            let centers: Vec<Vec3> = boxes.iter().map(Aabb::center).collect();
            bvh.split(boxes, &centers, &mut order, 0, boxes.len());
        }
        bvh.nodes.shrink_to_fit();
        (bvh, order)
    }

    fn split(
        &mut self,
        boxes: &[Aabb],
        centers: &[Vec3],
        order: &mut [u32],
        start: usize,
        end: usize,
    ) -> usize {
        let mut bounds = Aabb::EMPTY;
        let mut centroid_bounds = Aabb::EMPTY;
        for &i in &order[start..end] {
            bounds = bounds.union(&boxes[i as usize]);
            centroid_bounds.grow(centers[i as usize]);
        }
        let index = self.nodes.len();
        self.nodes.push(Node {
            bounds,
            first_or_right: start as u32,
            count: (end - start) as u32,
        });
        if end - start <= LEAF_SIZE {
            return index;
        }
        let extent: Vec3 = std::array::from_fn(|i| centroid_bounds.max[i] - centroid_bounds.min[i]);
        let axis = (0..3)
            .max_by(|&a, &b| extent[a].total_cmp(&extent[b]))
            .unwrap_or(0);
        if extent[axis] <= 0.0 {
            return index;
        }
        let mid = (start + end) / 2;
        order[start..end].select_nth_unstable_by(mid - start, |&a, &b| {
            centers[a as usize][axis].total_cmp(&centers[b as usize][axis])
        });
        self.split(boxes, centers, order, start, mid);
        let right = self.split(boxes, centers, order, mid, end);
        self.nodes[index].first_or_right = right as u32;
        self.nodes[index].count = 0;
        index
    }

    /// Items in leaves the ray enters within the current maximum: `visit` gets each and returns
    /// the new maximum distance (to stop at the closest hit) or `None` to stop.
    pub fn ray(
        &self,
        origin: Vec3,
        dir: Vec3,
        max: f32,
        visit: impl FnMut(u32, f32) -> Option<f32>,
    ) {
        self.ray_padded(origin, dir, [0.0; 3], max, visit);
    }

    /// Like `ray`, with each node's box grown by `pad` on each side (for swept shapes).
    pub fn ray_padded(
        &self,
        origin: Vec3,
        dir: Vec3,
        pad: Vec3,
        mut max: f32,
        mut visit: impl FnMut(u32, f32) -> Option<f32>,
    ) {
        if self.nodes.is_empty() {
            return;
        }
        let inv: Vec3 = dir.map(|d| 1.0 / d);
        let mut stack = Stack::new();
        while let Some(n) = stack.pop() {
            let node = &self.nodes[n];
            if node.bounds.ray_padded(pad, origin, inv, max).is_none() {
                continue;
            }
            if node.count > 0 {
                let first = node.first_or_right;
                for item in first..first + node.count {
                    match visit(item, max) {
                        Some(m) => max = max.min(m),
                        None => return,
                    }
                }
            } else {
                stack.push(node.first_or_right as usize);
                stack.push(n + 1);
            }
        }
    }

    /// Items in leaves overlapping `query`; `visit` returns false to stop.
    pub fn overlap(&self, query: &Aabb, mut visit: impl FnMut(u32) -> bool) {
        if self.nodes.is_empty() {
            return;
        }
        let mut stack = Stack::new();
        while let Some(n) = stack.pop() {
            let node = &self.nodes[n];
            if !node.bounds.overlaps(query) {
                continue;
            }
            if node.count > 0 {
                let first = node.first_or_right;
                for item in first..first + node.count {
                    if !visit(item) {
                        return;
                    }
                }
            } else {
                stack.push(node.first_or_right as usize);
                stack.push(n + 1);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_boxes() {
        let boxes: Vec<Aabb> = (0..100)
            .map(|i| Aabb {
                min: [i as f32, 0.0, 0.0],
                max: [i as f32 + 0.5, 1.0, 1.0],
            })
            .collect();
        let (bvh, order) = Bvh::build_ordered(&boxes);
        let stored: Vec<Aabb> = order.iter().map(|&i| boxes[i as usize]).collect();
        let query = Aabb {
            min: [10.2, 0.2, 0.2],
            max: [12.1, 0.3, 0.3],
        };
        let mut hits = Vec::new();
        bvh.overlap(&query, |i| {
            if stored[i as usize].overlaps(&query) {
                hits.push(order[i as usize]);
            }
            true
        });
        hits.sort();
        assert_eq!(hits, vec![10, 11, 12]);
        let mut seen = Vec::new();
        bvh.ray([-1.0, 0.5, 0.5], [1.0, 0.0, 0.0], 5.0, |i, max| {
            let inv = [1.0, f32::INFINITY, f32::INFINITY];
            if stored[i as usize].ray([-1.0, 0.5, 0.5], inv, max).is_some() {
                seen.push(order[i as usize]);
            }
            Some(max)
        });
        seen.sort();
        assert_eq!(seen, vec![0, 1, 2, 3, 4]);
        let mut padded = Vec::new();
        bvh.ray_padded(
            [-1.0, 1.25, 0.5],
            [1.0, 0.0, 0.0],
            [0.3; 3],
            3.0,
            |i, max| {
                let inv = [1.0, f32::INFINITY, f32::INFINITY];
                if stored[i as usize]
                    .padded([0.3; 3])
                    .ray([-1.0, 1.25, 0.5], inv, max)
                    .is_some()
                {
                    padded.push(order[i as usize]);
                }
                Some(max)
            },
        );
        padded.sort();
        assert_eq!(padded, vec![0, 1, 2]);
    }
}
