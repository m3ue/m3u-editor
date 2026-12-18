use super::Field;
use super::decoded::Decoded;
use super::messages::Message;
use crate::http::UploadedFile;

/// The formats that the `image` rule accepts, detected by content. SVG isn't one, because an SVG
/// file can carry scripts.
const IMAGES: [&str; 5] = ["jpg", "png", "gif", "bmp", "webp"];

pub(super) fn file(field: &Field<'_>) -> Option<Message> {
    every(field, Message::rule("file"), |_| true)
}

pub(super) fn image(field: &Field<'_>) -> Option<Message> {
    every(field, Message::rule("image"), |file| {
        file.extension().is_some_and(|extension| IMAGES.contains(&extension))
    })
}

/// Checks that the file's content is one of `types`. Each type is an extension such as `pdf`, a
/// MIME type such as `application/pdf`, or a family of MIME types such as `video/*`.
pub(super) fn mimes(field: &Field<'_>, types: &[String]) -> Option<Message> {
    let failure = Message::rule("mimes").with("values", types.join(", "));
    every(field, failure, |file| {
        types.iter().any(|kind| {
            if !kind.contains('/') {
                return file
                    .extension()
                    .is_some_and(|detected| normalize(kind) == normalize(detected));
            }
            file.content_type()
                .is_some_and(|detected| match kind.strip_suffix("/*") {
                    Some(family) => detected
                        .split('/')
                        .next()
                        .is_some_and(|detected| detected.eq_ignore_ascii_case(family)),
                    None => kind.eq_ignore_ascii_case(detected),
                })
        })
    })
}

pub(super) fn extensions(field: &Field<'_>, extensions: &[String]) -> Option<Message> {
    let failure = Message::rule("extensions").with("values", extensions.join(", "));
    every(field, failure, |file| {
        file.client_extension().is_some_and(|client| {
            extensions
                .iter()
                .any(|extension| extension.eq_ignore_ascii_case(client))
        })
    })
}

pub(super) fn min_kilobytes(field: &Field<'_>, min: usize) -> Option<Message> {
    let failure = Message::rule("min_kilobytes").with("min", min.to_string());
    every(field, failure, |file| file.size() >= kilobytes(min))
}

pub(super) fn max_kilobytes(field: &Field<'_>, max: usize) -> Option<Message> {
    let failure = Message::rule("max_kilobytes").with("max", max.to_string());
    every(field, failure, |file| file.size() <= kilobytes(max))
}

fn decoded_file<'a>(item: &'a Decoded<'a>) -> Option<&'a UploadedFile> {
    match item {
        Decoded::File(file) => Some(file),
        Decoded::Raw(value) => value.as_file(),
        _ => None,
    }
}

/// Whether the field holds an uploaded file, or a non-empty list/map of uploaded files, and every
/// file passes.
fn every(field: &Field<'_>, failure: Message, valid: impl Fn(&UploadedFile) -> bool) -> Option<Message> {
    use crate::http::input::InputKind;

    let passes = match field.decoded {
        Decoded::File(file) => valid(file),
        Decoded::List(items) => !items.is_empty() && items.iter().all(|item| decoded_file(item).is_some_and(&valid)),
        Decoded::Set(set) => {
            !set.items.is_empty() && set.items.iter().all(|item| decoded_file(item).is_some_and(&valid))
        }
        Decoded::Map(map) => {
            !map.entries.is_empty()
                && map
                    .entries
                    .iter()
                    .all(|(_, _, item)| decoded_file(item).is_some_and(&valid))
        }
        Decoded::Raw(value) => match value.kind() {
            InputKind::File(file) => valid(file),
            InputKind::Array(items) => !items.is_empty() && items.iter().all(|item| item.as_file().is_some_and(&valid)),
            InputKind::Object(items) => {
                !items.is_empty() && items.values().all(|item| item.as_file().is_some_and(&valid))
            }
            _ => false,
        },
        _ => false,
    };

    (!passes).then_some(failure)
}

fn kilobytes(count: usize) -> u64 {
    u64::try_from(count).unwrap_or(u64::MAX).saturating_mul(1024)
}

fn normalize(extension: &str) -> String {
    let extension = extension.to_ascii_lowercase();
    if extension == "jpeg" {
        "jpg".to_owned()
    } else {
        extension
    }
}
