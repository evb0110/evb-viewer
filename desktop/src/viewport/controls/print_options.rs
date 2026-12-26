//! Controls live only for the selected queue. Changing printers drops the
//! previous values, including a paper or binding the new printer may lack.
use super::{text, ui};
use crate::print::{Destination, Queue};
use gpui::{AnyElement, App, Entity, FocusHandle, Focusable, div, prelude::*, px};

type Picker = Entity<ui::Select<String>>;

pub(super) struct PrintOptions {
    paper: Option<Picker>,
    sides: Option<Picker>,
    copies: Option<Entity<ui::NumberField>>,
}

impl PrintOptions {
    pub(super) fn new(queue: &Queue, cx: &mut App) -> Self {
        fn picker(mut choices: Vec<ui::SelectOption<String>>, cx: &mut App) -> Option<Picker> {
            if choices.is_empty() {
                return None;
            }
            choices.insert(
                0,
                ui::SelectOption::new(String::new(), text(cx, "print.printerDefault")),
            );
            Some(ui::Select::new(choices, Some(String::new()), cx))
        }
        let paper = queue
            .paper
            .iter()
            .map(|v| ui::SelectOption::new(v.clone(), v.clone()))
            .collect();
        let sides = queue
            .sides
            .iter()
            .map(|&v| {
                let key = match v {
                    "one-sided" => "print.oneSide",
                    "two-sided-long-edge" => "print.longEdge",
                    _ => "print.shortEdge",
                };
                ui::SelectOption::new(v.to_owned(), text(cx, key))
            })
            .collect();
        Self {
            paper: picker(paper, cx),
            sides: picker(sides, cx),
            copies: queue.copies.map(|(min, max, initial)| {
                ui::NumberField::new(
                    ui::NumberFieldConfig::range(min.into(), max.into(), 1.),
                    Some(initial.into()),
                    text(cx, "print.copies"),
                    cx,
                )
            }),
        }
    }

    pub(super) fn destination(&self, queue: &Queue, cx: &mut App) -> Destination {
        let selected = |picker: &Option<Picker>| {
            picker
                .as_ref()?
                .read(cx)
                .selected()
                .filter(|s| !s.is_empty())
                .cloned()
        };
        let paper = selected(&self.paper);
        let sides = selected(&self.sides);
        let copies = self.copies.as_ref().and_then(|field| {
            field.update(cx, |number, cx| {
                let _ = number.commit_value(cx);
                number.value().map(|v| v as u32)
            })
        });
        Destination {
            name: queue.name.clone(),
            #[cfg(target_os = "linux")]
            ipp_uri: queue.ipp_uri.clone(),
            paper,
            sides,
            copies,
        }
    }

    pub(super) fn handles(&self, cx: &App) -> Vec<FocusHandle> {
        self.paper
            .iter()
            .chain(&self.sides)
            .map(|p| p.focus_handle(cx))
            .chain(self.copies.iter().map(|field| field.focus_handle(cx)))
            .collect()
    }

    pub(super) fn rows(&self, scale: f32, cx: &App) -> AnyElement {
        let row = |label: String, control: AnyElement| {
            div()
                .flex()
                .items_center()
                .justify_between()
                .gap(px(ui::tokens::SPACE_6XL * scale))
                .text_size(px(ui::tokens::TEXT_SIZE_BODY_SM * scale))
                .child(label)
                .child(div().min_w_0().w(px(200. * scale)).child(control))
        };
        let mut rows = div()
            .flex()
            .flex_col()
            .gap(px(ui::tokens::SPACE_SM * scale))
            .flex_none();
        for (picker, id, key) in [
            (&self.paper, "print-paper", "print.paper"),
            (&self.sides, "print-sides", "print.sides"),
        ] {
            if let Some(picker) = picker {
                let label = text(cx, key);
                rows = rows.child(row(
                    label.clone(),
                    ui::select(picker, id, label, cx).into_any_element(),
                ));
            }
        }
        let Some(copies) = &self.copies else {
            return rows.into_any_element();
        };
        let label = text(cx, "print.copies");
        rows.child(row(
            label.clone(),
            ui::number_field(
                copies,
                "print-copies",
                label,
                text(cx, "common.decrement"),
                text(cx, "common.increment"),
                cx,
            )
            .into_any_element(),
        ))
        .into_any_element()
    }
}
