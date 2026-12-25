//! Finds the places and sizes of the elements of an interface, in the way of `RectTransform` and the layout groups of Unity.
//!
//! As in Unity, all widths are found before the heights, because the height of a text depends on its width. The place of an
//! element is the one of its pivot, relative to the pivot of its parent. The vertical axis points up.

use glam::{Affine2, Quat, Vec2, Vec3, vec2};

use super::paint::Rect;

/// An element with its settings, and its place after `arrange`
#[derive(Clone, Debug)]
pub struct Element {
    pub parent: Option<usize>,
    pub children: Vec<usize>,
    /// Hidden elements are left out by layout groups.
    pub is_active: bool,
    pub anchor_min: Vec2,
    pub anchor_max: Vec2,
    pub position: Vec2,
    pub size_delta: Vec2,
    pub pivot: Vec2,
    pub rotation: Quat,
    pub scale: Vec3,
    pub group: Option<Group>,
    /// How the content decides about the width and the height
    pub fit: [Fit; 2],
    pub aspect: Option<(AspectMode, f32)>,
    /// Sizes from the component `LayoutElement`
    pub wanted: Option<Wanted>,
    /// The size of the element after everything is arranged
    pub size: Vec2,
    /// The place of the pivot from the pivot of the parent
    pub place: Vec2,
}

impl Default for Element {
    fn default() -> Self {
        Self {
            parent: None,
            children: Vec::new(),
            is_active: true,
            anchor_min: Vec2::splat(0.5),
            anchor_max: Vec2::splat(0.5),
            position: Vec2::ZERO,
            size_delta: Vec2::ZERO,
            pivot: Vec2::splat(0.5),
            rotation: Quat::IDENTITY,
            scale: Vec3::ONE,
            group: None,
            fit: [Fit::None; 2],
            aspect: None,
            wanted: None,
            size: Vec2::ZERO,
            place: Vec2::ZERO,
        }
    }
}

impl Element {
    /// The corners relative to the pivot
    pub fn rect(&self) -> Rect {
        Rect { min: -self.pivot * self.size, max: (Vec2::ONE - self.pivot) * self.size }
    }

    /// Turns points relative to the pivot into points relative to the pivot of the parent. Everything is seen from the front.
    pub fn matrix(&self) -> Affine2 {
        let (x, y) = (self.rotation * Vec3::X * self.scale.x, self.rotation * Vec3::Y * self.scale.y);
        Affine2::from_cols(x.truncate(), y.truncate(), self.place)
    }

    pub fn is_stretched(&self) -> bool {
        self.anchor_min.x < self.anchor_max.x && self.anchor_min.y < self.anchor_max.y
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Fit {
    #[default]
    None,
    Min,
    Preferred,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AspectMode {
    WidthControlsHeight,
    HeightControlsWidth,
    FitInParent,
    EnvelopeParent,
}

/// The settings of `LayoutElement`. Numbers below zero are not set.
#[derive(Clone, Copy, Debug)]
pub struct Wanted {
    pub is_ignored: bool,
    pub min: Vec2,
    pub preferred: Vec2,
    pub flexible: Vec2,
    pub priority: i64,
}

/// The borders inside of a layout group
#[derive(Clone, Copy, Debug, Default)]
pub struct Padding {
    pub left: f32,
    pub right: f32,
    pub top: f32,
    pub bottom: f32,
}

impl Padding {
    fn start(&self, axis: usize) -> f32 {
        if axis == 0 { self.left } else { self.top }
    }

    fn sum(&self, axis: usize) -> f32 {
        if axis == 0 { self.left + self.right } else { self.top + self.bottom }
    }
}

#[derive(Clone, Debug)]
pub struct Group {
    pub padding: Padding,
    /// From 0 (left and top) to 1 (right and bottom)
    pub alignment: Vec2,
    pub kind: GroupKind,
}

#[derive(Clone, Debug)]
pub enum GroupKind {
    Line { is_vertical: bool, spacing: f32, controls: [bool; 2], expands: [bool; 2], uses_scale: [bool; 2], is_reversed: bool },
    Grid { cell: Vec2, spacing: Vec2, corner: i64, is_vertical: bool, constraint: Constraint },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Constraint {
    Flexible,
    Columns(usize),
    Rows(usize),
}

/// The smallest and the best size of an element, and its share of the free space
#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct Sizes {
    min: f32,
    preferred: f32,
    flexible: f32,
}

/// Asks for the best size of the image or text of an element on an axis. The width is known when the height is asked for.
pub type ContentSize<'a> = dyn Fn(usize, usize, f32) -> f32 + 'a;

struct Arranger<'a> {
    elements: &'a mut [Element],
    content: &'a ContentSize<'a>,
    /// What the group and the content of each element need on the current axis
    sizes: Vec<Option<Sizes>>,
}

/// Arranges an element in a space, and everything below it.
pub fn arrange(elements: &mut [Element], root: usize, space: Vec2, content: &ContentSize) {
    let count = elements.len();
    let mut arranger = Arranger { elements, content, sizes: vec![None; count] };
    // Some widths depend on a height, which is only known after the first round.
    let rounds = if arranger.elements.iter().any(|e| e.aspect.is_some()) { 2 } else { 1 };
    for _ in 0..rounds {
        for axis in 0..2 {
            arranger.sizes.fill(None);
            arranger.anchor(root, axis, space[axis], 0.5);
            arranger.children(root, axis);
        }
    }
}

impl Arranger<'_> {
    /// Puts an element where its anchors are.
    fn anchor(&mut self, index: usize, axis: usize, space: f32, parent_pivot: f32) {
        let element = &self.elements[index];
        let start = (element.anchor_min[axis] - parent_pivot) * space;
        let length = (element.anchor_max[axis] - element.anchor_min[axis]) * space;
        let mut place = start + length * element.pivot[axis] + element.position[axis];
        let mut size = length + element.size_delta[axis];
        if let Some(fitted) = self.fitted(index, axis) {
            size = fitted;
        }
        let element = &self.elements[index];
        if let Some((mode, ratio)) = element.aspect.filter(|(_, ratio)| *ratio > 0.0) {
            let parent = element.parent.map(|p| self.elements[p].size);
            match (mode, parent) {
                (AspectMode::WidthControlsHeight, _) if axis == 1 => size = element.size.x / ratio,
                // The height is known from the first round.
                (AspectMode::HeightControlsWidth, _) if axis == 0 => size = element.size.y * ratio,
                (AspectMode::FitInParent | AspectMode::EnvelopeParent, Some(parent)) => {
                    let by_width = (parent.x < parent.y * ratio) == (mode == AspectMode::FitInParent);
                    size = if by_width { vec2(parent.x, parent.x / ratio) } else { vec2(parent.y * ratio, parent.y) }[axis];
                    place = (element.pivot[axis] - 0.5) * size + (0.5 - parent_pivot) * space;
                }
                _ => {}
            }
        }
        let element = &mut self.elements[index];
        element.size[axis] = size;
        element.place[axis] = place;
    }

    /// The size of an element which depends on its content
    fn fitted(&mut self, index: usize, axis: usize) -> Option<f32> {
        match self.elements[index].fit[axis] {
            Fit::None => None,
            Fit::Min => Some(self.sizes(index, axis).min),
            Fit::Preferred => Some(self.sizes(index, axis).preferred),
        }
    }

    /// Arranges everything below an element of which the size is known.
    fn children(&mut self, index: usize, axis: usize) {
        let (size, pivot) = (self.elements[index].size[axis], self.elements[index].pivot[axis]);
        for child in self.elements[index].children.clone() {
            self.anchor(child, axis, size, pivot);
        }
        if let Some(group) = self.elements[index].group.clone() {
            let members = self.members(index);
            match group.kind {
                GroupKind::Line { .. } => self.line(index, axis, &group, &members),
                GroupKind::Grid { .. } => self.grid(index, axis, &group, &members),
            }
        }
        for child in self.elements[index].children.clone() {
            self.children(child, axis);
        }
    }

    /// The children which a layout group moves
    fn members(&self, index: usize) -> Vec<usize> {
        let element = &self.elements[index];
        let is_member = |&child: &usize| {
            let child = &self.elements[child];
            child.is_active && !child.wanted.is_some_and(|wanted| wanted.is_ignored)
        };
        element.children.iter().copied().filter(is_member).collect()
    }

    /// What an element needs
    fn sizes(&mut self, index: usize, axis: usize) -> Sizes {
        if let Some(sizes) = self.sizes[index] {
            return sizes;
        }
        // This also ends circles.
        self.sizes[index] = Some(Sizes::default());
        let mut result = match self.elements[index].group.clone() {
            Some(group) => {
                let members = self.members(index);
                self.needed(index, axis, &group, &members)
            }
            None => Sizes::default(),
        };
        result.preferred = result.preferred.max((self.content)(index, axis, self.elements[index].size.x));
        if let Some(wanted) = &self.elements[index].wanted {
            // Settings of the element itself are more important than the ones of its content.
            let choose = |set: f32, other: f32| match (set >= 0.0, wanted.priority) {
                (true, 1..) => set,
                (true, 0) => set.max(other),
                _ => other,
            };
            result.min = choose(wanted.min[axis], result.min);
            result.preferred = choose(wanted.preferred[axis], result.preferred);
            result.flexible = choose(wanted.flexible[axis], result.flexible);
        }
        result.preferred = result.preferred.max(result.min);
        self.sizes[index] = Some(result);
        result
    }

    /// What a layout group needs for its members
    fn needed(&mut self, index: usize, axis: usize, group: &Group, members: &[usize]) -> Sizes {
        let padding = group.padding.sum(axis);
        match &group.kind {
            GroupKind::Line { is_vertical, spacing, .. } => {
                let mut total = Sizes { min: padding, preferred: padding, flexible: 0.0 };
                let is_across = *is_vertical != (axis == 1);
                for &member in members {
                    let (sizes, scale) = self.member(member, axis, group);
                    if is_across {
                        total.min = total.min.max(sizes.min * scale + padding);
                        total.preferred = total.preferred.max(sizes.preferred * scale + padding);
                        total.flexible = total.flexible.max(sizes.flexible * scale);
                    } else {
                        total.min += sizes.min * scale + spacing;
                        total.preferred += sizes.preferred * scale + spacing;
                        total.flexible += sizes.flexible * scale;
                    }
                }
                if !is_across && !members.is_empty() {
                    total.min -= spacing;
                    total.preferred -= spacing;
                }
                total.preferred = total.preferred.max(total.min);
                total
            }
            GroupKind::Grid { cell, spacing, constraint, .. } => {
                let count = members.len();
                let (min, preferred) = match (constraint, axis) {
                    (Constraint::Columns(columns), 0) => (*columns, *columns),
                    (Constraint::Rows(rows), 1) => (*rows, *rows),
                    (Constraint::Columns(other) | Constraint::Rows(other), _) => (count.div_ceil(*other), count.div_ceil(*other)),
                    (Constraint::Flexible, 0) => (1, (count as f32).sqrt().ceil() as usize),
                    (Constraint::Flexible, _) => {
                        let columns = fitting(self.elements[index].size.x - group.padding.sum(0), cell.x, spacing.x);
                        (count.div_ceil(columns), count.div_ceil(columns))
                    }
                };
                let space = |cells: usize| padding + (cell[axis] + spacing[axis]) * cells as f32 - spacing[axis];
                Sizes { min: space(min), preferred: space(preferred), flexible: 0.0 }
            }
        }
    }

    /// What a member of a line needs, and its scale if it counts
    fn member(&mut self, index: usize, axis: usize, group: &Group) -> (Sizes, f32) {
        let GroupKind::Line { controls, expands, uses_scale, .. } = &group.kind else { return (Sizes::default(), 1.0) };
        let mut sizes = if controls[axis] {
            self.sizes(index, axis)
        } else {
            let size = self.fitted(index, axis).unwrap_or(self.elements[index].size_delta[axis]);
            Sizes { min: size, preferred: size, flexible: 0.0 }
        };
        if expands[axis] {
            sizes.flexible = sizes.flexible.max(1.0);
        }
        (sizes, if uses_scale[axis] { self.elements[index].scale[axis] } else { 1.0 })
    }

    /// Where the content of a group starts, from its left or upper side
    fn start(&self, index: usize, axis: usize, group: &Group, needed: f32) -> f32 {
        let free = self.elements[index].size[axis] - needed - group.padding.sum(axis);
        group.padding.start(axis) + free * group.alignment[axis]
    }

    /// Puts a member of a group at a distance from the left or upper side.
    fn put(&mut self, parent: usize, index: usize, axis: usize, distance: f32, size: f32, scale: f32) {
        let (parent_size, parent_pivot) = (self.elements[parent].size[axis], self.elements[parent].pivot[axis]);
        let element = &mut self.elements[index];
        let pivot = element.pivot[axis];
        element.size[axis] = size;
        element.place[axis] = if axis == 0 {
            distance + size * pivot * scale - parent_pivot * parent_size
        } else {
            (1.0 - parent_pivot) * parent_size - distance - size * (1.0 - pivot) * scale
        };
    }

    fn line(&mut self, index: usize, axis: usize, group: &Group, members: &[usize]) {
        let GroupKind::Line { is_vertical, spacing, controls, is_reversed, .. } = &group.kind else { return };
        let size = self.elements[index].size[axis];
        let mut members = members.to_vec();
        if *is_reversed {
            members.reverse();
        }
        let alignment = group.alignment[axis];
        if *is_vertical != (axis == 1) {
            let inner = size - group.padding.sum(axis);
            for member in members {
                let (sizes, scale) = self.member(member, axis, group);
                let most = if sizes.flexible > 0.0 { size } else { sizes.preferred };
                let space = inner.min(most).max(sizes.min);
                let start = self.start(index, axis, group, space * scale);
                if controls[axis] {
                    self.put(index, member, axis, start, space, scale);
                } else {
                    self.put(index, member, axis, start + (space - sizes.min) * alignment, sizes.min, scale);
                }
            }
            return;
        }
        let total = self.needed(index, axis, group, &members);
        let mut distance = group.padding.start(axis);
        let mut share = 0.0;
        let free = size - total.preferred;
        if free > 0.0 {
            if total.flexible > 0.0 {
                share = free / total.flexible;
            } else {
                distance = self.start(index, axis, group, total.preferred - group.padding.sum(axis));
            }
        }
        let between = if total.min == total.preferred { 0.0 } else { ((size - total.min) / (total.preferred - total.min)).clamp(0.0, 1.0) };
        for member in members {
            let (sizes, scale) = self.member(member, axis, group);
            let space = sizes.min + (sizes.preferred - sizes.min) * between + sizes.flexible * share;
            if controls[axis] {
                self.put(index, member, axis, distance, space, scale);
            } else {
                self.put(index, member, axis, distance + (space - sizes.min) * alignment, sizes.min, scale);
            }
            distance += space * scale + spacing;
        }
    }

    fn grid(&mut self, index: usize, axis: usize, group: &Group, members: &[usize]) {
        let GroupKind::Grid { cell, spacing, corner, is_vertical, constraint } = &group.kind else { return };
        for &member in members {
            self.elements[member].size[axis] = cell[axis];
        }
        let count = members.len();
        // The columns can depend on the height, so everything is put into its place when both are known.
        if axis == 0 || count == 0 {
            return;
        }
        let inner = |axis: usize| self.elements[index].size[axis] - group.padding.sum(axis);
        let (columns, rows) = match *constraint {
            Constraint::Columns(columns) => (columns, count.div_ceil(columns)),
            Constraint::Rows(rows) => (count.div_ceil(rows), rows),
            Constraint::Flexible => (fitting(inner(0), cell.x, spacing.x), fitting(inner(1), cell.y, spacing.y)),
        };
        let used = if *is_vertical {
            let rows = rows.clamp(1, count);
            (columns.clamp(1, count.div_ceil(rows)), rows)
        } else {
            let columns = columns.clamp(1, count);
            (columns, rows.clamp(1, count.div_ceil(columns)))
        };
        let needed = |axis: usize, cells: usize| cells as f32 * (cell[axis] + spacing[axis]) - spacing[axis];
        let start = [self.start(index, 0, group, needed(0, used.0)), self.start(index, 1, group, needed(1, used.1))];
        for (number, &member) in members.iter().enumerate() {
            let (mut column, mut row) =
                if *is_vertical { (number / rows.max(1), number % rows.max(1)) } else { (number % columns, number / columns) };
            if corner % 2 == 1 {
                column = used.0.saturating_sub(column + 1);
            }
            if corner / 2 == 1 {
                row = used.1.saturating_sub(row + 1);
            }
            for (axis, number) in [column, row].into_iter().enumerate() {
                self.put(index, member, axis, start[axis] + (cell[axis] + spacing[axis]) * number as f32, cell[axis], 1.0);
            }
        }
    }
}

/// How many cells of a grid fit into a space
fn fitting(space: f32, cell: f32, spacing: f32) -> usize {
    if cell + spacing <= 0.0 {
        return usize::from(u16::MAX);
    }
    ((space + spacing + 0.001) / (cell + spacing)).floor().clamp(1.0, 65535.0) as usize
}

#[cfg(test)]
mod tests {
    use super::*;

    fn element(parent: Option<usize>, size: Vec2) -> Element {
        Element { parent, size_delta: size, ..Element::default() }
    }

    fn tree(mut elements: Vec<Element>) -> Vec<Element> {
        for index in 0..elements.len() {
            if let Some(parent) = elements[index].parent {
                elements[parent].children.push(index);
            }
        }
        arrange(&mut elements, 0, vec2(1000.0, 500.0), &|_, _, _| 0.0);
        elements
    }

    fn line(is_vertical: bool, controls: bool, expands: bool) -> Option<Group> {
        let padding = Padding { left: 10.0, right: 30.0, top: 5.0, bottom: 15.0 };
        let kind = GroupKind::Line {
            is_vertical,
            spacing: 10.0,
            controls: [controls; 2],
            expands: [expands; 2],
            uses_scale: [false; 2],
            is_reversed: false,
        };
        Some(Group { padding, alignment: vec2(0.0, 0.0), kind })
    }

    #[test]
    fn anchors_decide_about_place_and_size() {
        let mut root = element(None, Vec2::ZERO);
        (root.anchor_min, root.anchor_max) = (Vec2::ZERO, Vec2::ONE);
        let mut corner = element(Some(0), vec2(100.0, 50.0));
        (corner.anchor_min, corner.anchor_max, corner.pivot) = (Vec2::ONE, Vec2::ONE, Vec2::ONE);
        corner.position = vec2(-20.0, -10.0);
        let mut wide = element(Some(0), vec2(-200.0, 60.0));
        (wide.anchor_min, wide.anchor_max) = (Vec2::ZERO, vec2(1.0, 0.0));
        let elements = tree(vec![root, corner, wide]);
        assert_eq!(elements[0].size, vec2(1000.0, 500.0));
        assert_eq!((elements[1].place, elements[1].size), (vec2(480.0, 240.0), vec2(100.0, 50.0)));
        assert_eq!((elements[2].place, elements[2].size), (vec2(0.0, -250.0), vec2(800.0, 60.0)));
    }

    #[test]
    fn groups_arrange_their_members() {
        let mut row = element(None, vec2(400.0, 100.0));
        row.group = line(false, false, false);
        let mut hidden = element(Some(0), vec2(70.0, 70.0));
        hidden.is_active = false;
        let elements = tree(vec![row, element(Some(0), vec2(50.0, 20.0)), hidden, element(Some(0), vec2(30.0, 40.0))]);
        // The left side is at -200, and the upper side at 50.
        assert_eq!(elements[1].place, vec2(-200.0 + 10.0 + 25.0, 50.0 - 5.0 - 10.0));
        assert_eq!(elements[3].place, vec2(-200.0 + 10.0 + 50.0 + 10.0 + 15.0, 50.0 - 5.0 - 20.0));

        let mut column = element(None, vec2(400.0, 130.0));
        column.group = line(true, true, true);
        let elements = tree(vec![column, element(Some(0), Vec2::ZERO), element(Some(0), Vec2::ZERO)]);
        assert_eq!((elements[1].size, elements[2].size), (vec2(360.0, 50.0), vec2(360.0, 50.0)));
        assert_eq!(elements[2].place.y, 65.0 - 5.0 - 50.0 - 10.0 - 25.0);
    }

    #[test]
    fn content_decides_about_sizes() {
        let mut column = element(None, vec2(300.0, 0.0));
        (column.group, column.fit) = (line(true, false, false), [Fit::None, Fit::Preferred]);
        let elements = tree(vec![column, element(Some(0), vec2(50.0, 20.0)), element(Some(0), vec2(30.0, 40.0))]);
        assert_eq!(elements[0].size, vec2(300.0, 5.0 + 20.0 + 10.0 + 40.0 + 15.0));
    }

    #[test]
    fn grids_fill_rows() {
        let mut grid = element(None, vec2(250.0, 300.0));
        let (cell, spacing) = (vec2(100.0, 50.0), vec2(10.0, 10.0));
        let kind = GroupKind::Grid { cell, spacing, corner: 0, is_vertical: false, constraint: Constraint::Flexible };
        grid.group = Some(Group { padding: Padding::default(), alignment: vec2(0.5, 0.0), kind });
        let elements = tree((0..4).map(|i| if i == 0 { grid.clone() } else { element(Some(0), Vec2::ZERO) }).collect());
        assert_eq!(elements[1].size, cell);
        // Two cells need 210 of 250.
        assert_eq!(elements[1].place, vec2(-125.0 + 20.0 + 50.0, 150.0 - 25.0));
        assert_eq!(elements[2].place, vec2(-125.0 + 20.0 + 110.0 + 50.0, 150.0 - 25.0));
        assert_eq!(elements[3].place, vec2(-125.0 + 20.0 + 50.0, 150.0 - 60.0 - 25.0));
    }

    #[test]
    fn aspects_fill_the_parent() {
        let root = element(None, vec2(200.0, 100.0));
        let mut inside = element(Some(0), Vec2::ZERO);
        inside.aspect = Some((AspectMode::FitInParent, 1.0));
        let mut around = inside.clone();
        around.aspect = Some((AspectMode::EnvelopeParent, 1.0));
        let elements = tree(vec![root, inside, around]);
        assert_eq!((elements[1].size, elements[2].size), (vec2(100.0, 100.0), vec2(200.0, 200.0)));
    }
}
