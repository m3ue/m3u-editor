//! Output channel numbers (`ChannelNumber`, `ChannelNumberSequence`): a channel's own number
//! ("5", or "5.1" with a sub-channel), or the next in the playlist's sequence.

use std::collections::HashMap;
use std::fmt;

use laravel::db::sqlx::Row as _;

use super::channels::{self, Options, Vod};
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
    let full_sql = channels::query_with(
        playlist,
        full,
        Options {
            light: true,
            ..Options::default()
        },
    )
    .await?;
    let mut sequence = Sequence::new(&playlist.numbering);
    for row in full_sql.fetch_all().await? {
        let id: i64 = row.try_get("id")?;
        let pivot = |column: &str| -> laravel::Result<Option<i64>> {
            Ok(if custom {
                match column {
                    "pivot_channel_number" => row.try_get::<Option<i32>, _>(column)?.map(i64::from),
                    _ => row.try_get::<Option<i16>, _>(column)?.map(i64::from),
                }
            } else {
                None
            })
        };
        let number = sequence.next(resolve(
            row.try_get::<Option<i32>, _>("channel")?.map(i64::from),
            row.try_get::<Option<i16>, _>("channel_minor")?.map(i64::from),
            pivot("pivot_channel_number")?,
            pivot("pivot_channel_minor")?,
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
