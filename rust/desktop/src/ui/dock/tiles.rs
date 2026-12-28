use super::{Pane, Pos2, Rect, pos2};

pub(super) const HEADER: f32 = 30.;
const CHAT: f32 = 330.;
const SIDE: f32 = 270.;
const ROW: f32 = 306.;

#[derive(Clone, PartialEq, Debug)]
pub(super) struct Tiles(pub(super) Vec<Vec<Pane>>);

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

fn minimum(column: &[Pane]) -> f32 {
    column
        .iter()
        .map(|pane| match pane {
            Pane::Chat => CHAT,
            Pane::Files => 180.,
            Pane::Changes => 220.,
            _ => SIDE,
        })
        .fold(0., f32::max)
}

impl Tiles {
    pub fn items(&self) -> impl DoubleEndedIterator<Item = Pane> + '_ {
        self.0.iter().flatten().copied()
    }

    pub fn sync(&mut self, open: &[Pane], focus: &mut Pane) {
        self.retain(|item| open.contains(&item));
        for &item in open {
            if !self.items().any(|p| p == item) {
                if item == Pane::Terminal
                    && let Some(column) = self.0.last_mut()
                {
                    column.push(item);
                } else {
                    self.0.push(vec![item]);
                }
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
        area.width() >= self.0.iter().map(|column| minimum(column)).sum::<f32>()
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
        let mut slots = Vec::with_capacity(5);
        let side_count = self.0.len().saturating_sub(1);
        let side_width = match side_count {
            0 => 0.,
            // A project tree is a sidebar. Let the conversation absorb the extra width.
            1 if self.0.iter().any(|column| column == &[Pane::Files]) => 237.,
            1 if self.0.iter().any(|column| column == &[Pane::Changes]) => 360.,
            1 => (area.width() * 0.43).max(320.),
            _ => area.width() / self.0.len() as f32,
        }
        .min((area.width() - CHAT) / side_count.max(1) as f32);
        let squeeze = area.width() < CHAT + SIDE * side_count as f32
            || (side_count == 3
                && area.width() < 1240.
                && self.0.iter().any(|c| c.as_slice() == [Pane::Files]));
        let minimums: f32 = self.0.iter().map(|rows| minimum(rows)).sum();
        let extra = (area.width() - minimums).max(0.);
        let mut flexible = area.left();
        let weight = |col: &[Pane]| {
            if col.contains(&Pane::Chat) {
                3.
            } else if col == [Pane::Files] {
                0.
            } else {
                1.
            }
        };
        let total = self.0.iter().map(|col| weight(col)).sum::<f32>().max(1.);
        let mut x = area.left();
        let mut after_chat = false;
        for (index, rows) in self.0.iter().enumerate() {
            after_chat |= rows.contains(&Pane::Chat);
            let right = if index + 1 == self.0.len() {
                area.right()
            } else if squeeze {
                flexible += minimum(rows) + extra * weight(rows) / total;
                flexible.round()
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

    pub fn narrow(&self, area: Rect, drawer: Option<Pane>, keep_chat: bool) -> Plan {
        // Never repack or resize the stored grid to show a compact tool.
        let selected = drawer.filter(|p| self.items().any(|item| item == *p));
        if area.width() < CHAT + SIDE {
            return self.tabbed(area, selected.unwrap_or(Pane::Chat), keep_chat);
        }
        let Some(pane) = selected else {
            return Self::default().plan(area, Pane::Chat, true);
        };
        let mut chat = area;
        let mut tool = area;
        chat.max.x = (area.right() - 360.).max(area.left() + CHAT);
        tool.min.x = chat.right();
        Plan {
            tiles: Self(vec![vec![Pane::Chat], vec![pane]]),
            slots: vec![(Pane::Chat, chat), (pane, tool)],
            tabs: Vec::new(),
        }
    }

    pub fn tabbed(&self, area: Rect, focus: Pane, keep_chat: bool) -> Plan {
        if self.items().count() <= 1 {
            return self.plan(area, focus, keep_chat);
        }
        if area.width() < CHAT + SIDE {
            let pane = if keep_chat { Pane::Chat } else { focus };
            let mut body = area;
            body.min.y += HEADER;
            return Plan {
                tiles: Self(vec![vec![pane]]),
                slots: vec![(pane, body)],
                tabs: self.items().collect(),
            };
        }
        let tabs: Vec<_> = self.items().filter(|p| *p != Pane::Chat).collect();
        let current = if tabs.contains(&focus) {
            focus
        } else {
            tabs[0]
        };
        let tiles = Self(vec![vec![Pane::Chat], vec![current]]);
        let mut body = area;
        body.min.y += HEADER;
        let slots = tiles.slots(body);
        Plan { tiles, slots, tabs }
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

pub(super) struct Split {
    pub pair: (Pane, Pane, bool),
    pub hit: Rect,
    start: f32,
    size: f32,
    low: f32,
    high: f32,
}

impl Split {
    pub fn fraction(&self, point: Pos2) -> f32 {
        let value = if self.pair.2 { point.x } else { point.y };
        (value.clamp(self.low, self.high) - self.start) / self.size
    }
}

impl Plan {
    pub fn dividers(
        &mut self,
        sizes: &std::collections::HashMap<(Pane, Pane, bool), f32>,
    ) -> Vec<Split> {
        let mut result = vec![];
        if self.slots.len() < 2 {
            return result;
        }
        let mut offset = 0;
        for (i, column) in self.tiles.0.iter().enumerate() {
            let end = offset + column.len();
            let rows_start = result.len();
            for j in offset + 1..end {
                let (a, above) = self.slots[j - 1];
                let (b, below) = self.slots[j];
                let top = above.top();
                let height = below.bottom() - top;
                let min = if column.contains(&Pane::Chat) {
                    348.
                } else {
                    ROW
                };
                let low = top + min;
                let high = below.bottom() - min;
                if high <= low {
                    continue;
                }
                let key = (a, b, false);
                let y = sizes.get(&key).map_or(above.bottom(), |fraction| {
                    (top + height * fraction).round().clamp(low, high)
                });
                self.slots[j - 1].1.max.y = y;
                self.slots[j].1.min.y = y;
                result.push(Split {
                    pair: key,
                    start: top,
                    size: height,
                    low,
                    high,
                    hit: Rect::from_min_max(
                        pos2(above.left() + 4., y - 3.),
                        pos2(above.right() - 4., y + 3.),
                    ),
                });
            }
            if let Some(next) = self.tiles.0.get(i + 1) {
                let first = self.slots[offset].1;
                let second = self.slots[end].1;
                let left = first.left();
                let width = second.right() - left;
                let low = left + minimum(column);
                let high = second.right() - minimum(next);
                if high > low {
                    let key = (column[0], next[0], true);
                    let x = sizes.get(&key).map_or(first.right(), |fraction| {
                        (left + width * fraction).round().clamp(low, high)
                    });
                    for (_, r) in &mut self.slots[offset..end] {
                        r.max.x = x;
                    }
                    for (_, r) in &mut self.slots[end..end + next.len()] {
                        r.min.x = x;
                    }
                    for split in &mut result[rows_start..] {
                        split.hit.max.x = x - 4.;
                    }
                    result.push(Split {
                        pair: key,
                        start: left,
                        size: width,
                        low,
                        high,
                        hit: Rect::from_min_max(
                            pos2(x - 3., first.top()),
                            pos2(x + 3., self.slots[end - 1].1.bottom()),
                        ),
                    });
                }
            }
            offset = end;
        }
        result
    }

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
