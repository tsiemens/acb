use std::io::Write;

use clap::builder::styling::{AnsiColor, Effects, Style};
use tabled::settings::{
    object::{Cell, Columns, Rows},
    style::On,
    Alignment, Border,
};

use crate::{
    portfolio::{
        render::{CellKind, CellStyle, RenderTable},
        TxAction,
    },
    util::rw::WriteHandle,
};

use super::model::AcbWriter;

pub struct TextWriter {
    w: WriteHandle,
    /// Whether to add ANSI colour/style escape codes to the output.
    color: bool,
}

impl TextWriter {
    /// Creates a writer for plain (uncoloured) text.
    pub fn new(w: WriteHandle) -> TextWriter {
        TextWriter { w: w, color: false }
    }

    /// Creates a writer which adds ANSI colours if `color` is true.
    /// The caller is responsible for deciding if colour is appropriate
    /// (e.g. that the output is a terminal).
    pub fn new_with_color(w: WriteHandle, color: bool) -> TextWriter {
        TextWriter { w: w, color }
    }
}

fn action_style(action: TxAction) -> Style {
    match action {
        TxAction::Buy => AnsiColor::Blue.on_default(),
        TxAction::Sell => AnsiColor::Magenta.on_default(),
        TxAction::Roc | TxAction::RiCGDist | TxAction::RiDiv | TxAction::CGDiv => {
            AnsiColor::Cyan.on_default()
        }
        TxAction::Split | TxAction::Sfla => AnsiColor::Yellow.on_default(),
        TxAction::SummaryGain | TxAction::Balance => {
            Style::new().effects(Effects::DIMMED)
        }
    }
}

fn cell_kind_style(kind: CellKind) -> Style {
    match kind {
        CellKind::Gain => AnsiColor::Green.on_default(),
        CellKind::Loss => AnsiColor::Red.on_default(),
        CellKind::SuperficialLoss => {
            AnsiColor::Yellow.on_default().effects(Effects::BOLD)
        }
        CellKind::Action(action) => action_style(action),
        CellKind::Muted => Style::new().effects(Effects::DIMMED),
    }
}

/// Wraps each (non-empty) line of s in the escape codes of `style`.
/// Lines are styled individually, so that table borders and padding between
/// the lines of a multi-line cell are not affected.
fn paint_lines(s: &str, line_style: impl Fn(usize) -> Option<Style>) -> String {
    s.split('\n')
        .enumerate()
        .map(|(i, line)| match line_style(i) {
            Some(style) if !line.is_empty() => {
                format!("{}{line}{}", style.render(), style.render_reset())
            }
            _ => line.to_string(),
        })
        .collect::<Vec<String>>()
        .join("\n")
}

fn paint_cell(s: &str, style: Option<&CellStyle>) -> String {
    match style {
        Some(style) => paint_lines(s, |i| style.line_kind(i).map(cell_kind_style)),
        None => s.to_string(),
    }
}

/// For any string s, splits it so that it will fit into a column
/// of width `max_width`.
/// Newlines are respected. Only breaks across words, so if there
/// are any words longer than max_width, they will force the
/// line-width to exceed the max.
pub(crate) fn wrap_str_to_width(s: &str, max_width: usize) -> String {
    let mut new_lines = Vec::<String>::new();
    for line in s.split("\n") {
        if line.len() > max_width {
            let mut new_line = String::new();
            let words = line.split(" ");
            for word in words {
                if new_line.is_empty() {
                    new_line += word;
                } else {
                    if (new_line.len() + 1 + word.len()) > max_width {
                        // We need to wrap here.
                        new_lines.push(new_line);
                        new_line = word.to_string();
                    } else {
                        new_line += " ";
                        new_line += word;
                    }
                }
            }

            if !new_line.is_empty() {
                new_lines.push(new_line);
            }
        } else {
            new_lines.push(line.to_string());
        }
    }

    new_lines.join("\n")
}

struct CellBorder {
    top: char,
    bottom: char,
    left: char,
    right: char,
    top_left: char,
    top_right: char,
    bottom_left: char,
    bottom_right: char,
}

impl CellBorder {
    pub fn to_border(&self) -> Border<On, On, On, On> {
        Border::full(
            self.top,
            self.bottom,
            self.left,
            self.right,
            self.top_left,
            self.top_right,
            self.bottom_left,
            self.bottom_right,
        )
    }

    pub fn none() -> CellBorder {
        Self {
            top: ' ',
            bottom: ' ',
            left: ' ',
            right: ' ',
            top_left: ' ',
            top_right: ' ',
            bottom_left: ' ',
            bottom_right: ' ',
        }
    }
}

impl Default for CellBorder {
    fn default() -> Self {
        Self {
            top: '-',
            bottom: '-',
            left: '|',
            right: '|',
            top_left: '+',
            top_right: '+',
            bottom_left: '+',
            bottom_right: '+',
        }
    }
}

impl AcbWriter for TextWriter {
    fn print_render_table(
        &mut self,
        table_title: &str,
        _csv_file_name: &str,
        table_model: &RenderTable,
    ) -> Result<(), super::model::Error> {
        let map_write_err = |e| format!("{e}");

        let error_style = AnsiColor::Red.on_default().effects(Effects::BOLD);
        for err in &table_model.errors {
            let err_line = format!("[!] {}", err);
            let err_line = if self.color {
                paint_lines(&err_line, |_| Some(error_style))
            } else {
                err_line
            };
            writeln!(self.w, "{}", err_line).map_err(map_write_err)?;
        }
        if table_model.errors.len() > 0 {
            writeln!(self.w, "Printing parsed information state:")
                .map_err(map_write_err)?;
        }

        writeln!(self.w, "{}", table_title).map_err(map_write_err)?;

        let n_cols = table_model.header.len();
        let color = self.color;
        let styles = &table_model.styles;
        let header_style = Style::new().effects(Effects::BOLD);

        let mut table_bldr = tabled::builder::Builder::default();
        table_bldr.push_record(
            table_model
                .header
                .iter()
                .map(|h| {
                    let h = h.to_uppercase();
                    if color {
                        paint_lines(&h, |_| Some(header_style))
                    } else {
                        h
                    }
                })
                .collect::<Vec<String>>(),
        );
        let n_rows = table_model.rows.len();
        for (row_idx, row) in table_model.rows.iter().enumerate() {
            table_bldr.push_record(row.iter().enumerate().map(|(col, cell)| {
                let cell = match styles.column_wrap_widths.get(&col) {
                    Some(width) => wrap_str_to_width(cell, *width),
                    None => cell.clone(),
                };
                if color {
                    paint_cell(&cell, styles.cells.get(&(row_idx, col)))
                } else {
                    cell
                }
            }));
        }

        let footer_sep_row: Option<usize> = if table_model.footer.len() > 0 {
            let mut split_line = Vec::with_capacity(table_model.footer.len());
            split_line.resize_with(table_model.footer.len(), || String::new());
            table_bldr.push_record(split_line);
            if color {
                table_bldr.push_record(
                    table_model.footer.iter().enumerate().map(|(col, cell)| {
                        paint_cell(cell, styles.footer.get(&col))
                    }),
                );
            } else {
                table_bldr.push_record(table_model.footer.clone());
            }

            // footer row separator index
            Some(1 + n_rows)
        } else {
            None
        };

        let mut table = table_bldr.build();
        table.with(tabled::settings::Style::ascii());
        // Center the header
        table.modify(Rows::first(), Alignment::center());

        // Set top row borders (nothing on outer edge)
        table.modify(
            Rows::first(),
            CellBorder {
                top: ' ',
                top_left: ' ',
                top_right: ' ',
                ..Default::default()
            }
            .to_border(),
        );
        // Set left col borders
        table.modify(
            Columns::first(),
            CellBorder {
                left: ' ',
                top_left: '-',
                bottom_left: '-',
                ..Default::default()
            }
            .to_border(),
        );
        // Set right col borders
        table.modify(
            Columns::last(),
            CellBorder {
                right: ' ',
                top_right: '-',
                bottom_right: '-',
                ..Default::default()
            }
            .to_border(),
        );
        // Set upper-left corner borders
        table.modify(
            Cell::new(0, 0),
            CellBorder {
                left: ' ',
                top: ' ',
                top_right: ' ',
                top_left: ' ',
                bottom_left: '-',
                ..Default::default()
            }
            .to_border(),
        );
        // Set upper-right corner borders
        table.modify(
            Cell::new(0, n_cols - 1),
            CellBorder {
                right: ' ',
                top: ' ',
                top_right: ' ',
                top_left: ' ',
                bottom_right: '-',
                ..Default::default()
            }
            .to_border(),
        );

        // Set up the footer borders
        // The footer acts as a smaller table under the main table,
        // separated by a single blank row.
        if let Some(sep_row) = footer_sep_row {
            let footer_row = sep_row + 1;
            // By default, make the separator row and footer invisible,
            // without knocking out the bottom border of the main table.
            table.modify(
                Rows::single(sep_row),
                Border::new().set_left(' ').set_right(' '),
            );
            table.modify(Rows::single(footer_row), CellBorder::none().to_border());

            // Then, for each cell in the footer, give it a full border,
            // and re-add the borders into the separator, so it still looks
            // kind of connected to the main table.
            for (col, footer_cell) in table_model.footer.iter().enumerate() {
                if !footer_cell.is_empty() {
                    table.modify(
                        Cell::new(sep_row, col),
                        CellBorder::default().to_border(),
                    );
                    table.modify(
                        Cell::new(footer_row, col),
                        CellBorder::default().to_border(),
                    );
                }
            }
        }

        writeln!(self.w, "{table}").map_err(map_write_err)?;

        for note in &table_model.notes {
            writeln!(self.w, "{note}").map_err(map_write_err)?;
        }

        writeln!(self.w, "").map_err(map_write_err)?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use crate::{
        app::outfmt::model::AcbWriter,
        portfolio::render::{CellKind, CellStyle, RenderTable, TableStyles},
        util::rw::WriteHandle,
    };

    use super::{wrap_str_to_width, TextWriter};

    fn strip_ansi(s: &str) -> String {
        regex::Regex::new("\x1b\\[[0-9;]*m").unwrap().replace_all(s, "").to_string()
    }

    fn sample_table() -> RenderTable {
        let svec = |v: &[&str]| v.iter().map(|s| s.to_string()).collect();
        RenderTable {
            header: svec(&["Name", "Gain", "Memo"]),
            rows: vec![
                svec(&["a", "$1.00", "some memo"]),
                svec(&["bbbbbb", "-$20.00 *\n(SfL -$20.00; 1/1)", ""]),
            ],
            footer: svec(&["Total\n2020\n2021", "-$19.00\n$1.00\n-$20.00", ""]),
            notes: svec(&["a note"]),
            errors: svec(&["an error"]),
            styles: TableStyles {
                cells: HashMap::from([
                    ((0, 1), CellStyle::Whole(CellKind::Gain)),
                    ((0, 2), CellStyle::Whole(CellKind::Muted)),
                    ((1, 1), CellStyle::Whole(CellKind::SuperficialLoss)),
                ]),
                footer: HashMap::from([(
                    1,
                    CellStyle::PerLine(vec![
                        Some(CellKind::Loss),
                        None,
                        Some(CellKind::Loss),
                    ]),
                )]),
                column_wrap_widths: HashMap::from([(2, 5)]),
            },
        }
    }

    fn render(color: bool) -> String {
        let (wh, buff) = WriteHandle::string_buff_write_handle();
        let mut w = TextWriter::new_with_color(wh, color);
        w.print_render_table("Title", "", &sample_table()).unwrap();
        let out = buff.borrow_mut().export_string();
        out
    }

    #[test]
    fn test_color_output() {
        let plain = render(false);
        assert!(!plain.contains('\x1b'));

        let colored = render(true);
        assert!(colored.contains('\x1b'));
        // Escape codes must not affect layout
        assert_eq!(strip_ansi(&colored), plain);

        // Green gain, red loss lines, bold yellow superficial loss lines
        assert!(colored.contains("\x1b[32m$1.00\x1b[0m"));
        assert!(colored.contains("\x1b[31m-$19.00\x1b[0m"));
        assert!(colored.contains("\x1b[31m-$20.00\x1b[0m"));
        assert!(colored.contains("\x1b[33m(SfL -$20.00; 1/1)\x1b[0m"));
        // Each line of the multi-line cell is styled individually.
        assert!(colored.contains("\x1b[33m-$20.00 *\x1b[0m"));
        // The memo is wrapped, and each line styled
        assert!(colored.contains("\x1b[2msome\x1b[0m"));
        assert!(colored.contains("\x1b[2mmemo\x1b[0m"));
        assert!(colored.contains("\x1b[31m[!] an error\x1b[0m"));
    }

    #[test]
    fn test_wrap_str_to_width() {
        assert_eq!(wrap_str_to_width("", 10).as_str(), "");
        assert_eq!(wrap_str_to_width("Bla", 10).as_str(), "Bla");
        assert_eq!(wrap_str_to_width("  Bla  ", 10).as_str(), "  Bla  ");
        assert_eq!(wrap_str_to_width("Bla\n  ", 10).as_str(), "Bla\n  ");
        assert_eq!(wrap_str_to_width("Bla\nbla", 10).as_str(), "Bla\nbla");

        assert_eq!(
            wrap_str_to_width("Verylongword\nbla", 5).as_str(),
            "Verylongword\nbla"
        );
        assert_eq!(
            wrap_str_to_width("Verylongword bla", 5).as_str(),
            "Verylongword\nbla"
        );
        assert_eq!(
            wrap_str_to_width("Bla Verylongword", 5).as_str(),
            "Bla\nVerylongword"
        );
        assert_eq!(
            wrap_str_to_width("Bla1 bla2 bla3 bla4", 10).as_str(),
            "Bla1 bla2\nbla3 bla4"
        );
    }
}
