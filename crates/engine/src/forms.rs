//! Form fields: what can be filled in, and which pages change.
//!
//! A field is a small tree of objects: the field itself with its value and one or more widgets, the boxes that
//! show it on pages. A viewer draws a widget from a ready-made picture, its appearance. Changing a value
//! therefore means to draw new appearances for all widgets of the field; [`crate::fieldlook`] does that.

use std::collections::{BTreeSet, HashMap};

use kokodoc_mupdf::{Document, Error, Matrix, Obj, Rect, Result};

use crate::content::FontBook;
use crate::fieldlook::{self, Contents};

#[derive(Clone, Debug, PartialEq)]
pub enum FieldKind {
    Text {
        multiline: bool,
        password: bool,
        /// Greatest number of characters.
        limit: Option<usize>,
    },
    Check {
        on: bool,
    },
    Radio {
        on: bool,
    },
    Choice {
        options: Vec<String>,
        selected: Vec<usize>,
        /// Any other text can be typed as well.
        editable: bool,
        multiple: bool,
    },
}

/// A box on a page that can be filled in.
#[derive(Clone, Debug, PartialEq)]
pub struct Field {
    /// Position among the annotations of the page: names the field in commands.
    pub index: usize,
    /// In points from the upper left corner of the page.
    pub rect: Rect,
    pub kind: FieldKind,
    /// Text of the field; for choices what the reader sees.
    pub value: String,
    /// What the author of the form says about it.
    pub hint: String,
    pub read_only: bool,
    /// Size of the text in points, if it is not chosen automatically.
    pub font_size: Option<f32>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum FieldValue {
    Text(String),
    /// Switches a check box or radio button.
    Toggle,
    /// Chosen options, counted as in [`FieldKind::Choice`].
    Options(Vec<usize>),
}

const READ_ONLY: i64 = 1;
const MULTILINE: i64 = 1 << 12;
const PASSWORD: i64 = 1 << 13;
const STAYS_ON: i64 = 1 << 14;
const RADIO: i64 = 1 << 15;
const PUSH_BUTTON: i64 = 1 << 16;
const COMBO: i64 = 1 << 17;
const EDITABLE: i64 = 1 << 18;
const MULTIPLE: i64 = 1 << 21;
const COMB: i64 = 1 << 24;

/// Flags of annotations that are not shown: hidden, not for the screen.
const INVISIBLE: i64 = (1 << 1) | (1 << 5);

fn flags(field: &Obj) -> i64 {
    field.get_inheritable("Ff").and_then(|f| f.as_int()).unwrap_or(0)
}

/// Text of a string or of a stream with a long text.
fn text_of(doc: &Document, value: &Obj) -> Option<String> {
    if value.is_stream() {
        return doc.new_string(&value.stream().ok()?).ok()?.as_text();
    }
    value.as_text().or_else(|| value.as_name())
}

/// An option as it is stored and as the reader sees it.
struct Choice {
    stored: String,
    shown: String,
}

fn choices(doc: &Document, field: &Obj) -> Vec<Choice> {
    let options = field.get_inheritable("Opt").map(|o| o.items()).unwrap_or_default();
    let text = |o: &Obj| text_of(doc, o).unwrap_or_default();
    let choice = |option: &Obj| {
        if let (true, Some(stored), Some(shown)) = (option.is_array(), option.at(0), option.at(1)) {
            Choice { stored: text(&stored), shown: text(&shown) }
        } else {
            Choice { stored: text(option), shown: text(option) }
        }
    };
    options.iter().map(choice).collect()
}

/// Values of a choice as they are stored.
fn stored_values(doc: &Document, field: &Obj) -> Vec<String> {
    match field.get_inheritable("V") {
        Some(list) if list.is_array() => list.items().iter().filter_map(|v| text_of(doc, v)).collect(),
        Some(value) => text_of(doc, &value).into_iter().collect(),
        None => Vec::new(),
    }
}

/// Name of the state in which a button is on.
fn on_state(widget: &Obj) -> Option<String> {
    let looks = widget.get("AP")?;
    ["N", "D"].iter().find_map(|k| {
        let states = looks.get(k).filter(|s| !s.is_stream())?;
        states.entries().into_iter().map(|(name, _)| name).find(|name| name != "Off")
    })
}

fn is_on(widget: &Obj) -> bool {
    widget.get("AS").and_then(|s| s.as_name()).is_some_and(|s| s != "Off")
}

fn kind_of(doc: &Document, widget: &Obj) -> Option<(FieldKind, String)> {
    let flags = flags(widget);
    let has = |flag: i64| flags & flag != 0;
    let text = || widget.get_inheritable("V").and_then(|v| text_of(doc, &v)).unwrap_or_default();
    Some(match widget.get_inheritable("FT")?.as_name()?.as_str() {
        "Tx" => {
            let limit = widget.get_inheritable("MaxLen").and_then(|m| m.as_int()).filter(|m| *m > 0);
            let kind = FieldKind::Text {
                multiline: has(MULTILINE),
                password: has(PASSWORD),
                limit: limit.map(|m| m as usize),
            };
            (kind, text())
        }
        "Btn" if has(PUSH_BUTTON) => return None,
        "Btn" if has(RADIO) => (FieldKind::Radio { on: is_on(widget) }, String::new()),
        "Btn" => (FieldKind::Check { on: is_on(widget) }, String::new()),
        "Ch" => {
            let (options, values) = (choices(doc, widget), stored_values(doc, widget));
            let position = |v: &String| {
                options.iter().position(|o| o.stored == *v).or_else(|| options.iter().position(|o| o.shown == *v))
            };
            let selected: Vec<usize> = values.iter().filter_map(position).collect();
            let value = match selected[..] {
                [] => values.join("\n"),
                _ => selected.iter().map(|&i| options[i].shown.as_str()).collect::<Vec<_>>().join("\n"),
            };
            let kind = FieldKind::Choice {
                options: options.into_iter().map(|o| o.shown).collect(),
                selected,
                editable: has(COMBO) && has(EDITABLE),
                multiple: !has(COMBO) && has(MULTIPLE),
            };
            (kind, value)
        }
        _ => return None,
    })
}

/// Fields on a page that can be filled in.
pub(crate) fn on_page(doc: &Document, page: &Obj, to_view: &Matrix) -> Vec<Field> {
    let Some(notes) = page.get("Annots") else { return Vec::new() };
    let describe = |index: usize| {
        let widget = notes.at(index)?;
        let is_invisible = widget.get("F").and_then(|f| f.as_int()).unwrap_or(0) & INVISIBLE != 0;
        if !widget.get("Subtype")?.is_name("Widget") || is_invisible {
            return None;
        }
        let (kind, value) = kind_of(doc, &widget)?;
        let size = fieldlook::text_style(doc, &widget).size;
        Some(Field {
            index,
            rect: to_view.apply_rect(&widget.get("Rect")?.as_rect()?),
            kind,
            value,
            hint: widget.get_inheritable("TU").and_then(|t| t.as_text()).unwrap_or_default(),
            read_only: flags(&widget) & READ_ONLY != 0,
            font_size: Some(size).filter(|s| *s > 0.0),
        })
    };
    (0..notes.len()).filter_map(describe).collect()
}

/// The object that holds the value: the closest one upwards with a name.
fn head_of<'d>(widget: &Obj<'d>) -> Obj<'d> {
    let mut field = widget.clone();
    for _ in 0..32 {
        match field.get("Parent") {
            Some(parent) if field.get("T").is_none() => field = parent,
            _ => break,
        }
    }
    if field.get("T").is_some() { field } else { widget.clone() }
}

/// All boxes that show a field.
fn widgets_of<'d>(field: &Obj<'d>, depth: usize, found: &mut Vec<Obj<'d>>) {
    let kids = field.get("Kids").map(|k| k.items()).unwrap_or_default();
    if kids.is_empty() {
        found.push(field.clone());
    }
    // Kids with a name are fields of their own.
    for kid in kids.iter().filter(|k| depth < 32 && k.get("T").is_none()) {
        widgets_of(kid, depth + 1, found);
    }
}

/// Pages on which widgets are shown. One of them is known.
fn pages_of(doc: &Document, widgets: &[Obj], known: (usize, &Obj)) -> Result<BTreeSet<usize>> {
    let mut pages = BTreeSet::from([known.0]);
    let others: Vec<&Obj> = widgets.iter().filter(|w| w.number() != known.1.number()).collect();
    if others.is_empty() {
        return Ok(pages);
    }
    let objects = (0..doc.page_count()?).map(|i| doc.page_object(i)).collect::<Result<Vec<_>>>()?;
    let numbers: HashMap<i32, usize> =
        objects.iter().enumerate().filter_map(|(i, page)| Some((page.number()?, i))).collect();
    let mut lost = Vec::new();
    for widget in others {
        match widget.get("P").and_then(|p| numbers.get(&p.number()?)) {
            Some(page) => drop(pages.insert(*page)),
            None => lost.extend(widget.number()),
        }
    }
    if !lost.is_empty() {
        let shows = |page: &Obj| {
            let notes = page.get("Annots").map(|a| a.items()).unwrap_or_default();
            notes.iter().any(|n| n.number().is_some_and(|n| lost.contains(&n)))
        };
        pages.extend(objects.iter().enumerate().filter(|(_, page)| shows(page)).map(|(i, _)| i));
    }
    Ok(pages)
}

/// Changes the contents of a field and returns the pages that look different now.
pub(crate) fn fill(
    doc: &Document,
    fonts: &mut FontBook,
    page: usize,
    index: usize,
    value: &FieldValue,
) -> Result<BTreeSet<usize>> {
    let missing = || Error::new("the field does not exist");
    let unchanged = Ok(BTreeSet::new());
    let widget = doc.page_object(page)?.get("Annots").and_then(|a| a.at(index)).ok_or_else(missing)?;
    let (kind, old) = kind_of(doc, &widget).ok_or_else(missing)?;
    let field = head_of(&widget);
    let mut widgets = Vec::new();
    widgets_of(&field, 0, &mut widgets);
    // MuPDF looks for pages anew after every change: find them first.
    let pages = pages_of(doc, &widgets, (page, &widget))?;

    let contents = match (value, &kind) {
        (FieldValue::Toggle, FieldKind::Check { on } | FieldKind::Radio { on }) => {
            let is_radio = matches!(kind, FieldKind::Radio { .. });
            if *on && is_radio && flags(&widget) & STAYS_ON != 0 {
                return unchanged;
            }
            switch(doc, &field, &widgets, &widget, !on, is_radio)?;
            forget_xfa(doc)?;
            return Ok(pages);
        }
        (FieldValue::Text(text), FieldKind::Text { limit, .. }) => {
            let text: String = text.chars().take(limit.unwrap_or(usize::MAX)).collect();
            if text == old {
                return unchanged;
            }
            field.set("V", &doc.new_text(&text)?)?;
            Contents::Text(text)
        }
        (FieldValue::Text(text), FieldKind::Choice { editable: true, options, .. }) => {
            if *text == old {
                return unchanged;
            }
            if let Some(option) = options.iter().position(|o| o == text) {
                return fill(doc, fonts, page, index, &FieldValue::Options(vec![option]));
            }
            field.set("V", &doc.new_text(text)?)?;
            field.remove("I")?;
            Contents::Text(text.clone())
        }
        (FieldValue::Options(chosen), FieldKind::Choice { selected, options: shown, .. }) => {
            if chosen == selected {
                return unchanged;
            }
            choose(doc, &field, &choices(doc, &widget), chosen)?;
            if flags(&widget) & COMBO != 0 {
                Contents::Text(chosen.first().and_then(|&i| shown.get(i)).cloned().unwrap_or_default())
            } else {
                let top = widget.get_inheritable("TI").and_then(|t| t.as_int()).unwrap_or(0).max(0) as usize;
                Contents::List { options: shown.clone(), selected: chosen.clone(), top }
            }
        }
        _ => return Err(Error::new("the field cannot hold this value")),
    };
    // Formatted text would be shown instead of the new value.
    field.remove("RV")?;
    let (multiline, comb) = match kind {
        FieldKind::Text { multiline, limit, .. } => (multiline, limit.filter(|_| flags(&widget) & COMB != 0)),
        _ => (false, None),
    };
    let contents = match contents {
        Contents::Text(text) if matches!(kind, FieldKind::Text { password: true, .. }) => {
            Contents::Text("*".repeat(text.chars().count()))
        }
        other => other,
    };
    for widget in &widgets {
        if widget.number() != field.number() {
            widget.remove("V")?;
        }
        fieldlook::draw_text(doc, fonts, widget, &contents, multiline, comb)?;
    }
    forget_xfa(doc)?;
    Ok(pages)
}

/// Stores the chosen options of a field.
fn choose(doc: &Document, field: &Obj, options: &[Choice], chosen: &[usize]) -> Result<()> {
    let stored =
        chosen.iter().filter_map(|&i| options.get(i)).map(|o| doc.new_text(&o.stored)).collect::<Result<Vec<_>>>()?;
    match &stored[..] {
        [] => field.remove("V")?,
        [one] => field.set("V", one)?,
        many => {
            let list = doc.new_array()?;
            many.iter().try_for_each(|v| list.push(v))?;
            field.set("V", &list)?;
        }
    }
    let mut numbers = chosen.to_vec();
    numbers.sort_unstable();
    let list = doc.new_array()?;
    numbers.iter().try_for_each(|&i| list.push(&doc.new_int(i as i64)?))?;
    field.set("I", &list)
}

/// A second description of the form in another format would win over the fields in some programs.
fn forget_xfa(doc: &Document) -> Result<()> {
    match doc.trailer()?.get("Root").and_then(|r| r.get("AcroForm")) {
        Some(form) if form.get("XFA").is_some() => form.remove("XFA"),
        _ => Ok(()),
    }
}

/// Switches a check box or radio button; the other buttons of its group follow.
fn switch(doc: &Document, field: &Obj, widgets: &[Obj], widget: &Obj, on: bool, is_radio: bool) -> Result<()> {
    if on_state(widget).is_none() {
        let name = if is_radio {
            // Buttons of a group have to be told apart.
            let place = widgets.iter().position(|w| w.number() == widget.number()).unwrap_or(0);
            format!("Choice{}", place + 1)
        } else {
            "Yes".to_owned()
        };
        fieldlook::draw_button(doc, widget, &name, is_radio)?;
    }
    let state = on_state(widget).filter(|_| on).unwrap_or_else(|| "Off".into());
    field.set("V", &doc.new_name(&state)?)?;
    for widget in widgets {
        let own = on_state(widget).filter(|own| *own == state).unwrap_or_else(|| "Off".into());
        widget.set("AS", &doc.new_name(&own)?)?;
    }
    Ok(())
}
