use super::{Pane, Pos2, Rect, pos2};

pub(super) const HEADER: f32 = 32.;
const CHAT: f32 = 330.;
const SIDE: f32 = 270.;
const ROW: f32 = 306.;

#[derive(Clone, PartialEq, Debug)]
pub(super) struct Tiles(Vec<Vec<Pane>>);

impl Default for Tiles {
    fn default() -> Self {
        Self(vec![vec![Pane::Chat]])
    }
}

pub(super) struct Plan {
    pub tiles: Tiles,
    pub slots: Vec<(Pane, Rect)>,
    pub tabs: Vec<Pane>,
}

impl Tiles {
    pub fn items(&self) -> impl DoubleEndedIterator<Item = Pane> + '_ {
        self.0.iter().flatten().copied()
    }

    pub fn sync(&mut self, open: &[Pane], focus: &mut Pane) {
        self.retain(|item| open.contains(&item));
        for &item in open {
            if !self.items().any(|p| p == item) {
                self.0.push(vec![item]);
                *focus = item;
            }
        }
        if !open.contains(focus) {
            *focus = self.items().next_back().unwrap_or_default();
        }
    }

    fn retain(&mut self, keep: impl Fn(Pane) -> bool) {
        for column in &mut self.0 {
            column.retain(|p| keep(*p));
        }
        self.0.retain(|column| !column.is_empty());
    }

    fn fits(&self, area: Rect) -> bool {
        area.width() >= CHAT + SIDE * self.0.len().saturating_sub(1) as f32
            && self.0.iter().all(|rows| {
                rows.len() == 1
                    || area.height()
                        >= rows.len() as f32
                            * if rows.contains(&Pane::Chat) {
                                348.
                            } else {
                                ROW
                            }
            })
    }

    fn slots(&self, area: Rect) -> Vec<(Pane, Rect)> {
        let mut slots = Vec::with_capacity(6);
        let side_count = self.0.len().saturating_sub(1);
        let side_width = match side_count {
            0 => 0.,
            1 if self.0.iter().any(|col| col.as_slice() == [Pane::Details]) => 310.,
            1 => (area.width() * 0.43).max(320.),
            _ => area.width() / self.0.len() as f32,
        }
        .min((area.width() - CHAT) / side_count.max(1) as f32);
        let mut x = area.left();
        let mut after_chat = false;
        for (index, rows) in self.0.iter().enumerate() {
            after_chat |= rows.contains(&Pane::Chat);
            let right = if index + 1 == self.0.len() {
                area.right()
            } else if after_chat {
                (area.right() - side_width * (side_count - index) as f32).round()
            } else {
                (area.left() + side_width * (index + 1) as f32).round()
            };
            let edge = |i: usize| {
                if i == 0 {
                    area.top()
                } else if i == rows.len() {
                    area.bottom()
                } else {
                    (area.top() + area.height() * i as f32 / rows.len() as f32).round()
                }
            };
            for (i, pane) in rows.iter().enumerate() {
                slots.push((
                    *pane,
                    Rect::from_min_max(pos2(x, edge(i)), pos2(right, edge(i + 1))),
                ));
            }
            x = right;
        }
        slots
    }

    pub fn plan(&self, area: Rect, focus: Pane, keep_chat: bool) -> Plan {
        let layout = |tiles: Tiles, tabs: Vec<Pane>| {
            let mut body = area;
            if !tabs.is_empty() {
                body.min.y += HEADER;
            }
            let slots = tiles.slots(body);
            Plan { tiles, slots, tabs }
        };
        if self.fits(area) || self.items().count() <= 1 {
            return layout(self.clone(), Vec::new());
        }
        let sides: Vec<_> = self.items().filter(|p| *p != Pane::Chat).collect();
        let count = ((area.width() - CHAT) / SIDE).floor() as usize;
        if count > 0 {
            let mut packed = Self::default();
            for row in sides.chunks(sides.len().div_ceil(count)) {
                packed.0.push(row.to_vec());
            }
            if packed.fits(area) {
                return layout(packed, Vec::new());
            }
        }
        let ordered = self.items().collect::<Vec<_>>();
        let rows = ordered.len().div_ceil(count + 1);
        let packed = Self(ordered.chunks(rows).map(<[_]>::to_vec).collect());
        if packed.fits(area) {
            return layout(packed, Vec::new());
        }
        if count > 0 {
            let active = if focus == Pane::Chat {
                *sides.last().unwrap()
            } else {
                focus
            };
            return layout(Self(vec![vec![Pane::Chat], vec![active]]), sides);
        }
        let active = if keep_chat { Pane::Chat } else { focus };
        layout(Self(vec![vec![active]]), ordered)
    }

    fn moved(&self, source: Pane, target: Pane, edge: Edge) -> Option<Self> {
        if source == target || !self.items().any(|p| p == source) {
            return None;
        }
        let mut next = self.clone();
        if edge == Edge::Middle {
            for p in next.0.iter_mut().flatten() {
                if *p == source {
                    *p = target
                } else if *p == target {
                    *p = source
                }
            }
        } else {
            next.retain(|p| p != source);
            let index = next.0.iter().position(|col| col.contains(&target))?;
            match edge {
                Edge::Left | Edge::Right => next
                    .0
                    .insert(index + usize::from(edge == Edge::Right), vec![source]),
                Edge::Top | Edge::Bottom => {
                    let rows = &mut next.0[index];
                    let at = rows.iter().position(|p| *p == target)?;
                    rows.insert(at + usize::from(edge == Edge::Bottom), source);
                }
                Edge::Middle => unreachable!(),
            }
        }
        (next != *self).then_some(next)
    }
}

#[derive(PartialEq, Eq)]
enum Edge {
    Left,
    Right,
    Top,
    Bottom,
    Middle,
}

impl Edge {
    fn at(rect: Rect, pointer: Pos2) -> Self {
        let x = (pointer.x - rect.center().x) / rect.width();
        let y = (pointer.y - rect.center().y) / rect.height();
        if x.abs().max(y.abs()) < 0.22 {
            Self::Middle
        } else if x.abs() > y.abs() {
            if x < 0. { Self::Left } else { Self::Right }
        } else if y < 0. {
            Self::Top
        } else {
            Self::Bottom
        }
    }
}

impl Plan {
    pub fn proposal(&self, area: Rect, source: Pane, pointer: Pos2) -> Option<(Tiles, Rect)> {
        if !self.tabs.is_empty() {
            return None;
        }
        let &(target, rect) = self.slots.iter().find(|(_, r)| r.contains(pointer))?;
        let next = self.tiles.moved(source, target, Edge::at(rect, pointer))?;
        if !next.fits(area) {
            return None;
        }
        let (_, preview) = next.slots(area).into_iter().find(|(p, _)| *p == source)?;
        Some((next, preview))
    }
}
