use std::{fs::File, io, path::PathBuf};

use crate::util::{
    rc::RcRefCell,
    rw::{StringBuffer, WriteHandle},
};

use super::model::AcbWriter;

fn print_render_table_to_csv<W: std::io::Write>(
    writer: W,
    table_model: &crate::portfolio::render::RenderTable,
) -> Result<(), super::model::Error> {
    let mut csv_w = csv::WriterBuilder::new().has_headers(true).from_writer(writer);

    csv_w.write_record(&table_model.header).map_err(|e| e.to_string())?;
    for row in &table_model.rows {
        csv_w.write_record(row).map_err(|e| e.to_string())?;
    }
    if table_model.footer.len() > 0 {
        csv_w.write_record(&table_model.footer).map_err(|e| e.to_string())?;
    }

    let n_cols = table_model.header.len();

    for note in &table_model.notes {
        let mut note_record = Vec::<String>::with_capacity(n_cols);
        note_record.resize(n_cols, String::new());
        note_record[0] = note.clone();
        csv_w.write_record(note_record).map_err(|e| e.to_string())?;
    }

    csv_w.flush().map_err(|e| e.to_string())?;

    Ok(())
}

/// Writes all tables to a single CSV stream (e.g. stdout), for viewing and
/// piping into simple tools. The output is not one rectangular table.
///
/// Each table is written as:
///
/// ```text
/// <title>              <- one-cell record
/// [!] <error>          <- one-cell record per error (if any)
/// <header>
/// <rows...>
/// <footer>             <- if any
/// <note>               <- one-cell record per note
///                      <- blank line
/// ```
///
/// Cells are the same display strings as the per-file CsvWriter output.
pub struct CsvStreamWriter {
    csv_w: csv::Writer<WriteHandle>,
    /// Shares the stream of csv_w, for writing outside of the csv writer.
    raw_w: WriteHandle,
    /// Where the errors summary is printed, so as to not pollute the CSV.
    err_w: WriteHandle,
}

impl CsvStreamWriter {
    pub fn new(w: WriteHandle, err_w: WriteHandle) -> CsvStreamWriter {
        CsvStreamWriter {
            raw_w: w.clone(),
            csv_w: csv::WriterBuilder::new()
                .has_headers(false)
                .flexible(true)
                .from_writer(w),
            err_w,
        }
    }

    fn write_blank_line(&mut self) -> Result<(), super::model::Error> {
        // The csv writer would quote an empty record, so write directly.
        self.csv_w.flush().map_err(|e| e.to_string())?;
        io::Write::write_all(&mut self.raw_w, b"\n").map_err(|e| e.to_string())
    }
}

impl AcbWriter for CsvStreamWriter {
    fn print_render_table(
        &mut self,
        table_title: &str,
        _csv_file_name: &str,
        table_model: &crate::portfolio::render::RenderTable,
    ) -> Result<(), super::model::Error> {
        let map_err = |e: csv::Error| e.to_string();
        let w = &mut self.csv_w;
        w.write_record([table_title]).map_err(map_err)?;
        for err in &table_model.errors {
            w.write_record([format!("[!] {err}")]).map_err(map_err)?;
        }
        w.write_record(&table_model.header).map_err(map_err)?;
        for row in &table_model.rows {
            w.write_record(row).map_err(map_err)?;
        }
        if !table_model.footer.is_empty() {
            w.write_record(&table_model.footer).map_err(map_err)?;
        }
        for note in &table_model.notes {
            w.write_record([note]).map_err(map_err)?;
        }
        self.write_blank_line()
    }

    fn print_errors_summary(&mut self, secs_with_errors: &[String]) {
        let _ = io::Write::write_fmt(
            &mut self.err_w,
            format_args!(
                "[!] There are errors for the following securities: {}\n",
                secs_with_errors.join(", ")
            ),
        );
    }

    fn finish(mut self: Box<Self>) -> Result<(), super::model::Error> {
        self.csv_w.flush().map_err(|e| e.to_string())
    }
}

pub struct Utf8FileContent {
    pub file_name: String,
    pub content: String,
}

enum WriteMode {
    #[allow(dead_code)]
    Directory(PathBuf), // Not used in wasm32 mode
    Writer(WriteHandle),
    // Since the writer is dropped by finish, we need a way to retrieve the contents.
    // The creator must avoid getting a mutable reference until finish is called.
    Collection(RcRefCell<Vec<Utf8FileContent>>),
}

pub struct CsvWriter {
    mode: WriteMode,
}

impl CsvWriter {
    #[cfg(not(target_arch = "wasm32"))]
    pub fn new_to_output_dir(out_dir: &String) -> Result<CsvWriter, io::Error> {
        let dir_path = PathBuf::from(out_dir);
        crate::util::os::mk_writable_dir(&dir_path)?;
        Ok(CsvWriter {
            mode: WriteMode::Directory(dir_path),
        })
    }

    pub fn new_to_writer(wh: WriteHandle) -> CsvWriter {
        CsvWriter {
            mode: WriteMode::Writer(wh),
        }
    }

    pub fn new_to_collection(coll: RcRefCell<Vec<Utf8FileContent>>) -> CsvWriter {
        CsvWriter {
            mode: WriteMode::Collection(coll),
        }
    }
}

impl AcbWriter for CsvWriter {
    fn print_render_table(
        &mut self,
        _table_title: &str,
        csv_file_name: &str,
        table_model: &crate::portfolio::render::RenderTable,
    ) -> Result<(), super::model::Error> {
        match &mut self.mode {
            WriteMode::Directory(out_dir) => {
                let file_path = out_dir.join(PathBuf::from(csv_file_name));
                if let Some(parent) = file_path.parent() {
                    std::fs::create_dir_all(parent).map_err(|e| {
                        format!(
                            "Failed to create directory {:?}: {}",
                            parent.to_str(),
                            e
                        )
                    })?;
                }
                let fp = File::create(file_path.clone()).map_err(|e| {
                    format!("Failed to create {:?}: {}", file_path.to_str(), e)
                })?;
                let writer = Box::new(fp) as Box<dyn std::io::Write>;
                print_render_table_to_csv(writer, table_model)?;
                if crate::log::get_verbose() {
                    eprintln!("Wrote {}", file_path.display());
                }
                Ok(())
            }
            WriteMode::Writer(write_handle) => {
                let writer = Box::new(write_handle.clone());
                print_render_table_to_csv(writer, table_model)
            }
            WriteMode::Collection(contents) => {
                let mut writer = Box::new(StringBuffer::new());
                print_render_table_to_csv(&mut writer, table_model)?;

                let content = Utf8FileContent {
                    file_name: csv_file_name.to_string(),
                    content: writer.export_string(),
                };
                contents.borrow_mut().push(content);
                Ok(())
            }
        }
    }
}

enum ZipWriteMode {
    FilePath(PathBuf),
    Writer(WriteHandle),
}

pub struct CsvZipWriter {
    mode: ZipWriteMode,
    zip_writer: Option<crate::util::zip::ZipWriter>,
}

impl CsvZipWriter {
    pub fn new_to_file(zip_file_path: PathBuf) -> CsvZipWriter {
        CsvZipWriter {
            mode: ZipWriteMode::FilePath(zip_file_path),
            zip_writer: Some(crate::util::zip::ZipWriter::new()),
        }
    }

    pub fn new_to_writer(wh: WriteHandle) -> CsvZipWriter {
        CsvZipWriter {
            mode: ZipWriteMode::Writer(wh),
            zip_writer: Some(crate::util::zip::ZipWriter::new()),
        }
    }

    fn get_writer(
        &mut self,
    ) -> Result<Box<dyn std::io::Write>, super::model::Error> {
        match &self.mode {
            ZipWriteMode::FilePath(path) => {
                let file = File::create(path).map_err(|e| e.to_string())?;
                Ok(Box::new(file))
            }
            ZipWriteMode::Writer(write_handle) => Ok(Box::new(write_handle.clone())),
        }
    }
}

impl AcbWriter for CsvZipWriter {
    fn print_render_table(
        &mut self,
        _table_title: &str,
        csv_file_name: &str,
        table_model: &crate::portfolio::render::RenderTable,
    ) -> Result<(), super::model::Error> {
        if self.zip_writer.is_none() {
            return Err("Zip writer is not initialized".into());
        }

        let zip_writer = self.zip_writer.as_mut().unwrap();

        let mut file_writer = zip_writer.start_file(csv_file_name)?;
        let mut data_writer = file_writer.create_data_writer();

        print_render_table_to_csv(&mut data_writer, table_model)?;
        let (_, descriptor) = data_writer
            .finish()
            .map_err(|e| format!("Failed to finish zip data writer: {}", e))?;
        file_writer.finish(descriptor)?;
        Ok(())
    }

    fn finish(mut self: Box<Self>) -> Result<(), super::model::Error> {
        let mut writer = self.get_writer()?;

        if self.zip_writer.is_none() {
            return Err("Zip writer is not initialized".into());
        }
        let zip_writer = self.zip_writer.take().unwrap();
        zip_writer.finish().and_then(|zip_data: Vec<u8>| {
            io::Write::write_all(&mut writer, &zip_data)
                .map_err(|e| format!("Failed to write zip data: {}", e))
        })?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use crate::{
        app::outfmt::model::AcbWriter, portfolio::render::RenderTable,
        util::rw::WriteHandle,
    };

    use super::CsvStreamWriter;

    fn svec(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn test_csv_stream_writer() {
        let (wh, buff) = WriteHandle::string_buff_write_handle();
        let (err_wh, err_buff) = WriteHandle::string_buff_write_handle();
        let mut w: Box<dyn AcbWriter> = Box::new(CsvStreamWriter::new(wh, err_wh));

        let t1 = RenderTable {
            header: svec(&["A", "B", "Memo"]),
            rows: vec![svec(&["1", "$2.00", "multi\nline, memo"])],
            footer: svec(&["", "Total", "$2.00"]),
            notes: svec(&["a note"]),
            errors: svec(&["bad thing"]),
            ..Default::default()
        };
        let t2 = RenderTable {
            header: svec(&["Year", "Capital Gains"]),
            rows: vec![svec(&["2020", "$1.00"])],
            ..Default::default()
        };
        w.print_render_table("Transactions for FOO", "FOO.csv", &t1).unwrap();
        w.print_render_table("Aggregate Gains", "aggregate-gains.csv", &t2).unwrap();
        w.print_errors_summary(&svec(&["FOO"]));
        w.finish().unwrap();

        assert_eq!(
            buff.borrow_mut().export_string(),
            "Transactions for FOO\n\
             [!] bad thing\n\
             A,B,Memo\n\
             1,$2.00,\"multi\nline, memo\"\n\
             ,Total,$2.00\n\
             a note\n\
             \n\
             Aggregate Gains\n\
             Year,Capital Gains\n\
             2020,$1.00\n\
             \n"
        );
        assert_eq!(
            err_buff.borrow_mut().export_string(),
            "[!] There are errors for the following securities: FOO\n"
        );
    }
}
