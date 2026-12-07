use crate::portfolio::render::RenderTable;

pub type Error = String;

pub trait AcbWriter {
    fn print_render_table(
        &mut self,
        table_title: &str,
        csv_file_name: &str,
        table_model: &RenderTable,
    ) -> Result<(), Error>;

    /// Prints the summary of which securities had errors (after all tables
    /// have been printed). By default, this goes to stdout.
    fn print_errors_summary(&mut self, secs_with_errors: &[String]) {
        println!(
            "\n[!] There are errors for the following securities: {}",
            secs_with_errors.join(", ")
        );
    }

    fn finish(self: Box<Self>) -> Result<(), Error> {
        Ok(())
    }
}
