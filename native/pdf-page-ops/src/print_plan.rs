use super::*;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct ExportPlan {
    pub(super) choice: Choice,
    pub(super) view_mode: PrintViewMode,
    direction: Direction,
    pub(super) orientation: PrintOrientation,
    pub(super) target: Target,
    pub(super) preview_page: Option<u32>,
}

#[derive(Deserialize)]
#[serde(rename_all = "lowercase")]
pub(super) enum Choice {
    All,
    Pages(Vec<u32>),
}

#[derive(Deserialize)]
#[serde(rename_all = "lowercase")]
enum Direction {
    Ltr,
    Rtl,
}

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "lowercase", deny_unknown_fields)]
pub(super) enum Target {
    Natural,
    Fixed { width: f64, height: f64 },
}

impl ExportPlan {
    pub(super) fn validate(&self, total: usize) -> Result<()> {
        if total == 0 {
            return Err("Empty document".into());
        }
        if let Choice::Pages(pages) = &self.choice {
            if pages.is_empty()
                || pages[0] == 0
                || pages[pages.len() - 1] as usize > total
                || !pages.windows(2).all(|p| p[0] < p[1])
            {
                return Err(
                    "Expected nonempty, increasing source pages within the document".into(),
                );
            }
        }
        match self.target {
            Target::Natural if self.orientation != PrintOrientation::Auto => {
                return Err("Natural size requires auto orientation".into())
            }
            Target::Fixed { width, height }
                if !(width > 0. && width <= height && height.is_finite()) =>
            {
                return Err("Expected positive portrait paper dimensions".into())
            }
            _ => (),
        }
        Ok(())
    }

    pub(super) fn groups(&self, total: usize) -> Groups {
        Groups::new(
            self.choice.count(total),
            self.view_mode,
            matches!(self.direction, Direction::Rtl),
        )
    }

    pub(super) fn preview(
        &self,
        total: usize,
        number: u32,
        mut geometry: impl FnMut(u32) -> Result<PlacedPage>,
    ) -> Result<(u32, Vec<u8>)> {
        let groups = self.groups(total);
        let indices = groups
            .at(number.checked_sub(1).ok_or("Invalid preview page")? as usize)
            .ok_or("Preview page outside output")?;
        let mut pages = Vec::with_capacity(2);
        let mut slots = [None, None];
        for (slot, index) in slots.iter_mut().zip(indices) {
            if let Some(i) = index {
                *slot = Some(pages.len());
                pages.push(geometry(self.choice.source(i))?);
            }
        }
        let sheet = spread_sheet(&pages, slots, self.orientation, Some(self.target))?;
        let placements = sheet
            .draws
            .iter()
            .map(|(i, matrix)| {
                let page = &pages[*i];
                serde_json::json!({
                    "page":page.page_number,
                    "matrix":matrix,
                    "formMatrix":page.form_matrix()
                })
            })
            .collect::<Vec<_>>();
        Ok((
            groups.len as u32,
            serde_json::to_vec(
                &serde_json::json!({"width":sheet.width,"height":sheet.height,"placements":placements}),
            )?,
        ))
    }
}

pub(super) struct Groups {
    pub(super) len: usize,
    count: usize,
    mode: PrintViewMode,
    rtl: bool,
}

impl Groups {
    pub(super) fn new(count: usize, mode: PrintViewMode, rtl: bool) -> Self {
        let len = match mode {
            PrintViewMode::Single => count,
            PrintViewMode::Facing => count.div_ceil(2),
            PrintViewMode::FacingFirstSingle => usize::from(count > 0) + count / 2,
        };
        Self {
            len,
            count,
            mode,
            rtl,
        }
    }

    pub(super) fn at(&self, index: usize) -> Option<[Option<usize>; 2]> {
        if index >= self.len {
            return None;
        }
        let mut slots = match self.mode {
            PrintViewMode::Single => [Some(index), None],
            PrintViewMode::FacingFirstSingle if index == 0 => [None, Some(0)],
            mode => {
                let first = index * 2 - usize::from(mode == PrintViewMode::FacingFirstSingle);
                [Some(first), (first + 1 < self.count).then_some(first + 1)]
            }
        };
        if self.rtl {
            slots.swap(0, 1);
        }
        Some(slots)
    }
}

impl Target {
    pub(super) fn fit(
        self,
        w: f64,
        h: f64,
        orientation: PrintOrientation,
    ) -> Result<(f64, f64, f64)> {
        if !(w > 0. && h > 0. && w.is_finite() && h.is_finite()) {
            return Err("Invalid source dimensions".into());
        }
        let Self::Fixed { width, height } = self else {
            return Ok((w, h, 1.));
        };
        let fit = |x: f64, y: f64| (x / w).min(y / h).min(1.);
        let turn = match orientation {
            PrintOrientation::Auto => fit(height, width) > fit(width, height) * 1.01,
            PrintOrientation::Portrait => false,
            PrintOrientation::Landscape => true,
        };
        let (x, y) = if turn {
            (height, width)
        } else {
            (width, height)
        };
        let mut scale = fit(x, y);
        if w * scale > x || h * scale > y {
            scale = scale.next_down();
        }
        if scale <= 0. {
            return Err("Invalid paper scale".into());
        }
        Ok((x, y, scale))
    }
}

impl Choice {
    pub(super) fn count(&self, total: usize) -> usize {
        match self {
            Choice::All => total,
            Choice::Pages(pages) => pages.len(),
        }
    }

    pub(super) fn pages(&self, total: usize) -> impl Iterator<Item = u32> + '_ {
        (0..self.count(total)).map(|index| self.source(index))
    }

    fn source(&self, index: usize) -> u32 {
        match self {
            Choice::All => index as u32 + 1,
            Choice::Pages(pages) => pages[index],
        }
    }
}
