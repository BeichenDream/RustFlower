use std::fmt::{self, Display};
use std::io;

use anstream::{AutoStream, ColorChoice};
use clap::builder::styling::{AnsiColor, Style};

pub(super) const TITLE: Style = AnsiColor::BrightMagenta.on_default().bold();
pub(super) const ACCENT: Style = AnsiColor::Cyan.on_default();
pub(super) const SUMMARY: Style = ACCENT.bold();
pub(super) const SUCCESS: Style = AnsiColor::Green.on_default().bold();
pub(super) const WARNING: Style = AnsiColor::Yellow.on_default();
pub(super) const ERROR: Style = AnsiColor::Red.on_default().bold();
pub(super) const DETAIL: Style = Style::new().dimmed();

#[derive(Clone, Copy)]
pub(super) struct Theme {
  pub(super) enabled: bool,
}

impl Theme {
  pub(super) fn detect(terminal: bool, no_color: bool) -> Self {
    Self { enabled: terminal && !no_color && AutoStream::choice(&io::stdout()) != ColorChoice::Never }
  }

  pub(super) fn choice(self) -> ColorChoice {
    if self.enabled { ColorChoice::Always } else { ColorChoice::Never }
  }

  pub(super) fn paint(self, style: Style, text: impl Display) -> impl Display {
    Styled { style: if self.enabled { style } else { Style::new() }, text }
  }
}

struct Styled<T> {
  style: Style,
  text: T,
}

impl<T: Display> Display for Styled<T> {
  fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
    write!(f, "{}{}{}", self.style, self.text, self.style.render_reset())
  }
}
