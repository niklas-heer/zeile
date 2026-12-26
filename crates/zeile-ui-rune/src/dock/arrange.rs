//! Which panel goes where: the arithmetic behind the docks, without drawing anything.

use std::rc::Rc;

use zeile_protocol::{MIN_SIDEBAR_HEIGHT, MIN_SIDEBAR_WIDTH, SidebarSide};

use super::Dock;

/// The least a second column or strip gets. With less room, panels share the first.
const SECOND_W: f32 = 260.0;
const SECOND_H: f32 = 160.0;
/// The least each panel gets beside others in one column or strip. With less, they are tabs.
const SHARED_H: f32 = 170.0;
const SHARED_W: f32 = 260.0;
/// Height of the bar that holds folded panels.
pub(super) const FOLDED_H: f32 = 28.0;

/// Something that docks: the sidebar rail or a plugin panel.
#[derive(Clone, Copy, Debug)]
pub(super) struct Item {
    pub(super) dock: Dock,
    pub(super) side: SidebarSide,
    /// The width or height someone dragged it to.
    pub(super) dragged: Option<f32>,
    pub(super) used: u64,
}

/// Panels that share one column or strip.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct Group {
    pub(super) side: SidebarSide,
    pub(super) members: Rc<[Dock]>,
    /// Width of a column, height of a strip.
    pub(super) size: f32,
    /// The one to show when there is no room for all of them.
    pub(super) front: Option<Dock>,
}

impl Group {
    pub(super) fn holds_rail(&self) -> bool {
        self.members.contains(&Dock(None))
    }

    pub(super) fn is_rail(&self) -> bool {
        *self.members == [Dock(None)]
    }
}

/// Where everything that docks goes in one frame.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct Plan {
    pub(super) groups: Vec<Group>,
    pub(super) floats: Vec<Dock>,
    pub(super) folded: Vec<Dock>,
}

impl Plan {
    pub(super) fn sum(&self, horizontal: bool) -> f32 {
        let groups = self.groups.iter();
        groups
            .filter(|g| g.side.is_horizontal() == horizontal)
            .map(|g| g.size)
            .sum()
    }

    pub(super) fn bar_h(&self) -> f32 {
        if self.folded.is_empty() {
            0.0
        } else {
            FOLDED_H
        }
    }

    /// The pixels everything docked takes from the panes: `[width, height]`. A floating
    /// panel takes none.
    pub(crate) fn reserved(&self) -> [f32; 2] {
        [self.sum(false), self.sum(true) + self.bar_h()]
    }

    pub(super) fn at(&self, side: SidebarSide) -> f32 {
        self.groups
            .iter()
            .filter(|g| g.side == side)
            .map(|g| g.size)
            .sum()
    }
}

/// The room there is, and how it is meant to be used.
#[derive(Clone, Copy, Debug)]
pub(super) struct Room {
    pub(super) body: [f32; 2],
    /// What the editor keeps.
    pub(super) editor: [f32; 2],
    /// The configured size of a column and of a strip.
    pub(super) size: [f32; 2],
}

/// Shares `room` between the editor and `items`, the rail first among them.
pub(super) fn arrange(room: &Room, items: &[Item]) -> Plan {
    let docked = |horizontal: bool| -> Vec<Item> {
        let on = |i: &&Item| !i.side.is_floating() && i.side.is_horizontal() == horizontal;
        items.iter().filter(on).copied().collect()
    };
    let [w, h] = room.body;
    let (mut groups, mut folded) = share(
        &docked(false),
        [SidebarSide::Left, SidebarSide::Right],
        w - room.editor[0],
        [MIN_SIDEBAR_WIDTH as f32, SECOND_W],
        room.size[0],
    );
    let bar = if folded.is_empty() { 0.0 } else { FOLDED_H };
    let (strips, more) = share(
        &docked(true),
        [SidebarSide::Top, SidebarSide::Bottom],
        h - bar - room.editor[1],
        [MIN_SIDEBAR_HEIGHT as f32, SECOND_H],
        room.size[1],
    );
    groups.extend(strips);
    folded.extend(more);
    // The keyboard goes to the sidebar first.
    groups.sort_by_key(|g| !g.holds_rail());
    let mut plan = Plan {
        groups,
        floats: items
            .iter()
            .filter(|i| i.side.is_floating())
            .map(|i| i.dock)
            .collect(),
        folded,
    };
    let rail_h: f32 = plan
        .groups
        .iter()
        .filter(|g| g.is_rail() && g.side.is_horizontal())
        .map(|g| g.size)
        .sum();
    let column = (h - plan.bar_h() - rail_h, SHARED_H);
    let strip = (w - plan.sum(false), SHARED_W);
    for g in &mut plan.groups {
        let (long, each) = if g.side.is_horizontal() {
            strip
        } else {
            column
        };
        if g.members.len() > 1 && g.members.len() as f32 * each > long {
            g.front = items
                .iter()
                .filter(|i| g.members.contains(&i.dock))
                .max_by_key(|i| i.used)
                .map(|i| i.dock);
        }
    }
    plan
}

/// Docks `items` along one axis in at most `free` pixels, or folds them. How they are
/// grouped depends on the window and never on a dragged size, so a drag regroups nothing.
fn share(
    items: &[Item],
    [near, far]: [SidebarSide; 2],
    free: f32,
    [least, second]: [f32; 2],
    size: f32,
) -> (Vec<Group>, Vec<Dock>) {
    if items.is_empty() {
        return Default::default();
    }
    let rail = items.iter().find(|i| i.dock.0.is_none());
    let at = |side, with_rail: bool| -> (SidebarSide, Vec<Item>) {
        let on = |i: &&Item| i.side == side && (with_rail || i.dock.0.is_some());
        (side, items.iter().filter(on).copied().collect())
    };
    let home = rail.map_or_else(
        || {
            if at(far, true).1.is_empty() {
                near
            } else {
                far
            }
        },
        |r| r.side,
    );
    let tries = [
        // The sidebar and the panels beside each other,
        vec![
            (home, rail.into_iter().copied().collect()),
            at(near, false),
            at(far, false),
        ],
        // one column at each side,
        vec![at(near, true), at(far, true)],
        // or one for all.
        vec![(home, items.to_vec())],
    ];
    for mut columns in tries {
        columns.retain(|(_, members)| !members.is_empty());
        let n = columns.len() as f32;
        let floor = if columns.len() > 1 {
            second.min(size)
        } else {
            least
        };
        if n * floor > free {
            continue;
        }
        let want = |members: &[Item]| members.iter().find_map(|i| i.dragged).unwrap_or(size);
        let total: f32 = columns.iter().map(|(_, m)| want(m)).sum();
        // Too wide together: each gives up the same part of what it has above the least.
        let part = if total > free {
            (free - n * least) / (total - n * least)
        } else {
            1.0
        };
        let groups = columns.into_iter().map(|(side, members)| Group {
            side,
            size: (least + (want(&members) - least) * part).floor(),
            members: members.iter().map(|i| i.dock).collect(),
            front: None,
        });
        return (groups.collect(), Vec::new());
    }
    (Vec::new(), items.iter().map(|i| i.dock).collect())
}

#[cfg(test)]
mod tests {
    use SidebarSide::{Bottom, Floating, Left, Right, Top};

    use super::*;

    const RAIL: Dock = Dock(None);
    /// Fifty characters and eight rows in the default font.
    const EDITOR: [f32; 2] = [506.0, 214.0];

    fn room(w: f32, h: f32) -> Room {
        Room {
            body: [w, h],
            editor: EDITOR,
            size: [316.0, 260.0],
        }
    }

    fn items(rail: Option<SidebarSide>, panels: &[SidebarSide]) -> Vec<Item> {
        let item = |dock, side, used| Item {
            dock,
            side,
            dragged: None,
            used,
        };
        let rail = rail.map(|side| item(RAIL, side, 0));
        let panels = panels.iter().enumerate();
        rail.into_iter()
            .chain(panels.map(|(i, &side)| item(Dock(Some(i)), side, i as u64 + 1)))
            .collect()
    }

    fn members(plan: &Plan) -> Vec<Vec<Dock>> {
        plan.groups.iter().map(|g| g.members.to_vec()).collect()
    }

    fn slots(range: std::ops::Range<usize>) -> Vec<Dock> {
        range.map(|i| Dock(Some(i))).collect()
    }

    #[test]
    fn a_lone_dock_has_its_configured_size() {
        let plan = |side| arrange(&room(1280.0, 742.0), &items(Some(side), &[]));
        assert_eq!(plan(Right).reserved(), [316.0, 0.0]);
        assert_eq!(plan(Left).reserved(), [316.0, 0.0]);
        assert_eq!(plan(Top).reserved(), [0.0, 260.0]);
        assert_eq!(plan(Bottom).reserved(), [0.0, 260.0]);
        assert_eq!(plan(Floating).reserved(), [0.0, 0.0]);
    }

    #[test]
    fn the_editor_keeps_its_room_whatever_docks() {
        const SIDES: [SidebarSide; 5] = [Right, Left, Top, Bottom, Floating];
        let mut cases = 0;
        for w in [420.0, 560.0, 735.0, 900.0, 1100.0, 1440.0, 2560.0] {
            for h in [288.0, 342.0, 542.0, 842.0] {
                for n in 0..=4_u32 {
                    for code in 0..5_usize.pow(n) {
                        let sides: Vec<_> =
                            (0..n).map(|i| SIDES[code / 5_usize.pow(i) % 5]).collect();
                        for rail in [None, Some(Right), Some(Left), Some(Bottom)] {
                            let items = items(rail, &sides);
                            check(&room(w, h), &items);
                            cases += 1;
                        }
                    }
                }
            }
        }
        assert_eq!(cases, 7 * 4 * 781 * 4);
    }

    fn check(room: &Room, items: &[Item]) {
        let plan = arrange(room, items);
        let what = || format!("{room:?} {items:?} {plan:?}");
        let [w, h] = plan.reserved();
        // A body smaller than what the editor wants belongs to the editor alone, apart from
        // the bar with the folded panels.
        let least_w = EDITOR[0].min(room.body[0]);
        let least_h = EDITOR[1].min(room.body[1] - plan.bar_h());
        assert!(room.body[0] - w >= least_w - 0.01, "{}", what());
        assert!(room.body[1] - h >= least_h - 0.01, "{}", what());
        // Nothing is lost and nothing is there twice.
        let mut placed: Vec<Dock> = members(&plan).concat();
        placed.extend(plan.floats.iter().chain(&plan.folded));
        assert_eq!(placed.len(), items.len(), "{}", what());
        assert!(items.iter().all(|i| placed.contains(&i.dock)), "{}", what());
        for g in &plan.groups {
            let least = if g.side.is_horizontal() { 120.0 } else { 220.0 };
            assert!(g.size >= least, "{}", what());
            assert!(g.front.is_none_or(|f| g.members.contains(&f)), "{}", what());
        }
        for side in [Left, Right, Top, Bottom] {
            let at_side = plan
                .groups
                .iter()
                .filter(|g| g.side == side && !g.is_rail());
            assert!(at_side.count() <= 1, "{}", what());
        }
    }

    #[test]
    fn panels_at_one_edge_share_a_column_and_turn_into_tabs() {
        for (h, stacked) in [(542.0, 3), (842.0, 4), (342.0, 2), (288.0, 1)] {
            for n in 1..=4 {
                let plan = arrange(&room(900.0, h), &items(None, &[Right; 4][..n]));
                assert_eq!(members(&plan), [slots(0..n)]);
                assert_eq!(plan.reserved(), [316.0, 0.0]);
                // The one that came last is in front.
                let front = (n > stacked).then_some(Dock(Some(n - 1)));
                assert_eq!(plan.groups[0].front, front, "{n} at {h}");
            }
        }
        // Side by side in a strip.
        let plan = arrange(&room(900.0, 842.0), &items(None, &[Bottom; 3]));
        assert_eq!((plan.groups.len(), plan.groups[0].front), (1, None));
        let plan = arrange(&room(900.0, 842.0), &items(None, &[Bottom; 4]));
        assert_eq!(plan.groups[0].front, Some(Dock(Some(3))));
    }

    #[test]
    fn columns_join_before_anything_folds() {
        let at = |w, rail, panels: &[_]| members(&arrange(&room(w, 542.0), &items(rail, panels)));
        let all = [vec![RAIL], slots(0..2)].concat();
        // The sidebar has its own column while there is room for two.
        let two = [Right, Right];
        assert_eq!(at(1440.0, Some(Right), &two), [vec![RAIL], slots(0..2)]);
        assert_eq!(at(900.0, Some(Right), &two), std::slice::from_ref(&all));
        // So do the two edges.
        assert_eq!(at(1440.0, None, &[Left, Right]), [slots(0..1), slots(1..2)]);
        assert_eq!(at(900.0, None, &[Left, Right]), [slots(0..2)]);
        let plan = arrange(&room(900.0, 542.0), &items(Some(Left), &two));
        assert_eq!(members(&plan), [all]);
        assert_eq!(plan.groups[0].side, Left, "where the sidebar is");
        // With no room for one column, they all fold.
        let plan = arrange(&room(720.0, 542.0), &items(Some(Right), &two));
        assert_eq!((plan.groups.len(), plan.folded.len()), (0, 3));
        assert_eq!(plan.reserved(), [0.0, FOLDED_H]);
    }

    #[test]
    fn a_drag_takes_only_what_the_editor_can_spare() {
        let mut wide = items(Some(Right), &[Left]);
        wide[0].dragged = Some(560.0);
        let plan = arrange(&room(1200.0, 542.0), &wide);
        let [w, _] = plan.reserved();
        assert!(w <= 1200.0 - EDITOR[0] && w > 1200.0 - EDITOR[0] - 3.0);
        assert!(plan.groups[0].size > plan.groups[1].size);
        // It never changes who shares a column.
        assert_eq!(members(&plan), [vec![RAIL], slots(0..1)]);
    }
}
