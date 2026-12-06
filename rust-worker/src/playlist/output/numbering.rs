//! Output channel numbers (`ChannelNumber`, `ChannelNumberSequence`): a channel's own number
//! ("5", or "5.1" with a sub-channel), or the next in the playlist's sequence.

use std::collections::HashMap;
use std::fmt;

use laravel::db::{self, AnyRow};
use laravel::stream::TryStreamExt;

use super::channels::{self, Vod};
use super::{IdChannelBy, Numbering, Playlist};

/// `int|string|null`: a whole number, or a "major.minor" string.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Number {
    Whole(i64),
    Sub(String),
}

impl Number {
    /// PHP truthiness (`! $channelNumber`): 0 is false, a "5.1" string is true.
    pub fn is_truthy(&self) -> bool {
        match self {
            Self::Whole(number) => *number != 0,
            Self::Sub(text) => !text.is_empty() && text != "0",
        }
    }
}

impl fmt::Display for Number {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Whole(number) => write!(f, "{number}"),
            Self::Sub(text) => f.write_str(text),
        }
    }
}

/// `ChannelNumber::format()`.
pub fn format(major: Option<i64>, minor: Option<i64>) -> Option<Number> {
    let major = major?;
    let minor = minor.unwrap_or(0);
    Some(if minor > 0 {
        Number::Sub(format!("{major}.{minor}"))
    } else {
        Number::Whole(major)
    })
}

/// `ChannelNumber::resolve()`: a custom playlist's pivot number (with its own minor) when
/// set, else the channel's.
pub fn resolve(
    channel: Option<i64>,
    minor: Option<i64>,
    pivot: Option<i64>,
    pivot_minor: Option<i64>,
) -> Option<Number> {
    if pivot.is_some_and(|pivot| pivot != 0) {
        return format(pivot, pivot_minor);
    }
    format(channel, minor)
}

/// `ChannelNumberSequence`.
#[derive(Debug, Clone)]
pub struct Sequence {
    current: i64,
    force: bool,
    auto_increment: bool,
    identifies_by_number: bool,
}

impl Sequence {
    pub fn new(numbering: &Numbering) -> Self {
        let force = numbering.force_channel_numbering;
        let auto_increment = numbering.auto_channel_increment;
        Self {
            current: if auto_increment || force {
                numbering.channel_start - 1
            } else {
                0
            },
            force,
            auto_increment,
            identifies_by_number: numbering.id_channel_by == IdChannelBy::Number,
        }
    }

    /// `next()`: the channel's own number, or the next in the sequence.
    pub fn next(&mut self, number: Option<Number>) -> Option<Number> {
        let has_number = number.as_ref().is_some_and(Number::is_truthy);
        if self.force || (!has_number && (self.auto_increment || self.identifies_by_number)) {
            return Some(Number::Whole(self.advance()));
        }
        number
    }

    /// `advance()`.
    pub fn advance(&mut self) -> i64 {
        self.current += 1;
        self.current
    }
}

/// `ChannelNumberSequence::isPositional()`.
pub fn is_positional(playlist: &Playlist) -> bool {
    let numbering = &playlist.numbering;
    numbering.force_channel_numbering
        || numbering.auto_channel_increment
        || numbering.id_channel_by == IdChannelBy::Number
}

/// A channel's own numbers, as the light copy of the output query reads them (a custom
/// playlist's pivot numbers too).
struct NumberedChannel {
    id: i64,
    channel: Option<i64>,
    channel_minor: Option<i64>,
    pivot_channel_number: Option<i64>,
    pivot_channel_minor: Option<i64>,
}

impl db::FromRow for NumberedChannel {
    fn from_row(row: &AnyRow) -> laravel::Result<Self> {
        let pivot = row.column_names().contains(&"pivot_channel_number");
        Ok(Self {
            id: row.try_get("id")?,
            channel: row.try_get("channel")?,
            channel_minor: row.try_get("channel_minor")?,
            pivot_channel_number: if pivot {
                row.try_get("pivot_channel_number")?
            } else {
                None
            },
            pivot_channel_minor: if pivot {
                row.try_get("pivot_channel_minor")?
            } else {
                None
            },
        })
    }
}

/// The second half of `ChannelNumberSequence::numbersFor()`: the numbers the `wanted`
/// channels get in the full listing's sequence, walking a light copy of the full query.
pub async fn numbers_in_sequence<V>(
    playlist: &Playlist,
    full: Vod,
    wanted: &HashMap<i64, V>,
    custom: bool,
) -> laravel::Result<HashMap<i64, Option<Number>>> {
    let mut numbers = HashMap::new();
    if wanted.is_empty() {
        return Ok(numbers);
    }
    let mut columns = vec!["channels.id", "channels.channel", "channels.channel_minor"];
    if custom {
        columns.extend([
            "channel_custom_playlist.channel_number as pivot_channel_number",
            "channel_custom_playlist.channel_minor as pivot_channel_minor",
        ]);
    }
    let full_query = channels::order(playlist, channels::scope(playlist, full).await?.select(columns));
    let mut rows = full_query.cursor::<NumberedChannel>();
    let mut sequence = Sequence::new(&playlist.numbering);
    while let Some(row) = rows.try_next().await? {
        let id = row.id;
        let number = sequence.next(resolve(
            row.channel,
            row.channel_minor,
            row.pivot_channel_number,
            row.pivot_channel_minor,
        ));
        if wanted.contains_key(&id) {
            numbers.insert(id, number);
            if numbers.len() == wanted.len() {
                break;
            }
        }
    }
    Ok(numbers)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn numbering(force: bool, auto: bool, by: IdChannelBy, start: i64) -> Numbering {
        Numbering {
            include_vod_in_m3u: false,
            include_series_in_m3u: false,
            id_channel_by: by,
            auto_channel_increment: auto,
            channel_start: start,
            force_channel_numbering: force,
            sort_by_channel_number: false,
        }
    }

    #[test]
    fn numbers_like_the_editor() {
        assert_eq!(format(Some(7), Some(2)), Some(Number::Sub("7.2".into())));
        assert_eq!(format(Some(7), Some(0)), Some(Number::Whole(7)));
        assert_eq!(resolve(Some(2), Some(1), Some(7), None), Some(Number::Whole(7)));
        assert_eq!(
            resolve(Some(2), Some(1), Some(0), Some(3)),
            Some(Number::Sub("2.1".into()))
        );

        let mut forced = Sequence::new(&numbering(true, false, IdChannelBy::TvgId, 100));
        assert_eq!(forced.next(Some(Number::Whole(5))), Some(Number::Whole(100)));
        assert_eq!(forced.advance(), 101);

        let mut auto = Sequence::new(&numbering(false, true, IdChannelBy::TvgId, 5));
        assert_eq!(auto.next(Some(Number::Whole(9))), Some(Number::Whole(9)));
        assert_eq!(auto.next(Some(Number::Whole(0))), Some(Number::Whole(5)));
        assert_eq!(auto.next(None), Some(Number::Whole(6)));

        let mut plain = Sequence::new(&numbering(false, false, IdChannelBy::TvgId, 5));
        assert_eq!(plain.next(None), None);
        let mut by_number = Sequence::new(&numbering(false, false, IdChannelBy::Number, 5));
        assert_eq!(by_number.next(None), Some(Number::Whole(1)));
    }
}
