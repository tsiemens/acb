use clap::builder::styling::{AnsiColor, Effects, Styles};

/// Colour palette for clap `--help` and error output.
///
/// clap (via anstream) handles TTY detection and NO_COLOR/CLICOLOR, so help is
/// only coloured when written to a terminal.
pub const CLI_STYLES: Styles = Styles::styled()
    .header(AnsiColor::Green.on_default().effects(Effects::BOLD))
    .usage(AnsiColor::Green.on_default().effects(Effects::BOLD))
    .literal(AnsiColor::Cyan.on_default().effects(Effects::BOLD))
    .placeholder(AnsiColor::Cyan.on_default())
    .error(AnsiColor::Red.on_default().effects(Effects::BOLD))
    .valid(AnsiColor::Cyan.on_default().effects(Effects::BOLD))
    .invalid(AnsiColor::Yellow.on_default().effects(Effects::BOLD));
