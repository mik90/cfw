//! Optional ANSI styling shared by snapshot formatters.
use core::fmt;

use crate::time::FrameworkTime;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Tone {
    Plain,
    Bold,
    Yellow,
    BoldYellow,
}

/// Styling applied to snapshot output.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SnapshotStyle {
    color: bool,
}

impl SnapshotStyle {
    pub const fn new(color: bool) -> Self {
        Self { color }
    }

    #[cfg(feature = "color")]
    fn write_display<W: fmt::Write + ?Sized>(
        &self,
        writer: &mut W,
        tone: Tone,
        value: impl fmt::Display,
    ) -> fmt::Result {
        if !self.color || tone == Tone::Plain {
            return write!(writer, "{value}");
        }
        use anstyle::{AnsiColor, Color, Effects, Style};
        let style = match tone {
            Tone::Plain => Style::new(),
            Tone::Bold => Style::new().effects(Effects::BOLD),
            Tone::Yellow => Style::new().fg_color(Some(Color::Ansi(AnsiColor::Yellow))),
            Tone::BoldYellow => Style::new()
                .effects(Effects::BOLD)
                .fg_color(Some(Color::Ansi(AnsiColor::Yellow))),
        };
        write!(writer, "{}", style.render())?;
        write!(writer, "{value}")?;
        write!(writer, "{}", style.render_reset())
    }

    #[cfg(not(feature = "color"))]
    fn write_display<W: fmt::Write + ?Sized>(
        &self,
        writer: &mut W,
        _tone: Tone,
        value: impl fmt::Display,
    ) -> fmt::Result {
        let _ = self.color;
        write!(writer, "{value}")
    }

    /// Write a quoted callback name in bold yellow.
    pub fn write_callback_name<W: fmt::Write + ?Sized>(
        &self,
        writer: &mut W,
        name: &str,
    ) -> fmt::Result {
        writer.write_str("\"")?;
        self.write_display(writer, Tone::BoldYellow, name)?;
        writer.write_str("\"")
    }

    /// Write a quoted channel name in unbolded yellow.
    pub fn write_channel_name<W: fmt::Write + ?Sized>(
        &self,
        writer: &mut W,
        name: &str,
    ) -> fmt::Result {
        writer.write_str("\"")?;
        self.write_display(writer, Tone::Yellow, name)?;
        writer.write_str("\"")
    }

    /// Write a bold, uncolored snapshot value.
    pub fn write_value<W: fmt::Write + ?Sized>(
        &self,
        writer: &mut W,
        value: impl fmt::Display,
    ) -> fmt::Result {
        self.write_display(writer, Tone::Bold, value)
    }

    /// Write a bold timestamp value.
    pub fn write_timestamp<W: fmt::Write + ?Sized>(
        &self,
        writer: &mut W,
        value: impl fmt::Display,
    ) -> fmt::Result {
        self.write_value(writer, value)
    }

    /// Write the non-negative offset from `from` to `to` as a relative time.
    pub fn write_relative_time<W: fmt::Write + ?Sized>(
        &self,
        writer: &mut W,
        from: FrameworkTime,
        to: FrameworkTime,
    ) -> fmt::Result {
        let offset = to
            .to_nanoseconds()
            .saturating_sub(from.to_nanoseconds())
            .max(0);
        self.write_timestamp(writer, FrameworkTime::from_nanos(offset))
    }
}
