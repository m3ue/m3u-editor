//! One `<programme>`, built like `EpgCacheService::applyProgrammeElement()` and stored like
//! `EpgProgrammeStore::dehydrate()`: canonical key order, keys at their empty default left out.

use serde::{Deserialize, Serialize};

use super::episode::{self, EpisodeNumber};
use super::subtree::{Node, Subtree};
use crate::support::php_url as url;
use crate::support::{json, numbers, strings};

/// `App\Services\EpgProgrammeArtwork::ROLES`
const ARTWORK_ROLES: [&str; 5] = ["poster", "backdrop", "still", "person", "character"];

#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Image {
    pub url: String,
    #[serde(rename = "type")]
    pub kind: String,
    pub width: i64,
    pub height: i64,
    pub orient: String,
    pub size: i64,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Url {
    pub system: String,
    pub value: String,
}

/// The stored JSON blob. Field order is `EpgProgrammeStore::EMPTY_PROGRAMME`'s.
#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Programme {
    #[serde(skip_serializing_if = "String::is_empty")]
    pub title: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub subtitle: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub desc: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub category: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub episode_num: String,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub episode_nums: Vec<EpisodeNumber>,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub rating: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub icon: String,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub images: Vec<Image>,
    #[serde(skip_serializing_if = "is_false")]
    pub new: bool,
    #[serde(skip_serializing_if = "is_false")]
    pub previously_shown: bool,
    #[serde(skip_serializing_if = "is_false")]
    pub premiere: bool,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub urls: Vec<Url>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub production_year: Option<i64>,
}

fn is_false(value: &bool) -> bool {
    !value
}

impl Programme {
    /// Every element under the programme, in document order, like the editor's
    /// `while ($innerReader->read())` loop.
    pub fn from_subtree(subtree: &Subtree) -> Self {
        let mut programme = Programme::default();
        let mut cursor = 0;

        while cursor < subtree.nodes.len() {
            if let Node::Start(index) = subtree.nodes[cursor] {
                cursor = programme.apply(subtree, index, cursor);
            }
            cursor += 1;
        }

        programme
    }

    /// `EpgProgrammeStore::insert()`'s blob.
    pub fn to_json(&self) -> String {
        json::json_encode(self)
    }

    /// Applies one element; returns the cursor to continue from (`<rating>` reads ahead).
    fn apply(&mut self, subtree: &Subtree, index: usize, cursor: usize) -> usize {
        let element = &subtree.elements[index];
        let text = || strings::trim(strings::or_empty(&element.text)).to_string();
        let attribute = |name: &str| element.attribute(name);
        // `trim($reader->getAttribute($name) ?: '')`
        let trimmed_attribute =
            |name: &str| strings::trim(strings::or_empty(attribute(name).unwrap_or(""))).to_string();
        // `(int) ($reader->getAttribute($name) ?: 0)`
        let int_attribute = |name: &str| numbers::int(strings::or_empty(attribute(name).unwrap_or("")));

        match element.name.as_str() {
            "title" => self.title = text(),
            "sub-title" => self.subtitle = text(),
            "desc" => self.desc = text(),
            "category" if strings::falsy(&self.category) => self.category = text(),
            "icon" if element.depth == 1 => {
                let image_url = trimmed_attribute("src");
                let first_icon = strings::falsy(&self.icon);
                if first_icon {
                    self.icon = image_url.clone();
                }
                let has_metadata = ["type", "orient", "width", "height", "size"]
                    .iter()
                    .any(|name| attribute(name).is_some());
                if !strings::falsy(&image_url) && (!first_icon || has_metadata) {
                    self.images.push(Image {
                        url: image_url,
                        kind: trimmed_attribute("type").to_ascii_lowercase(),
                        width: int_attribute("width"),
                        height: int_attribute("height"),
                        orient: trimmed_attribute("orient").to_ascii_uppercase(),
                        size: int_attribute("size"),
                    });
                }
            }
            "image" if element.depth == 1 => {
                let kind = trimmed_attribute("type").to_ascii_lowercase();
                let image_url = text();
                if !image_url.is_empty() && ARTWORK_ROLES.contains(&kind.as_str()) {
                    self.images.push(Image {
                        url: image_url,
                        kind,
                        orient: trimmed_attribute("orient").to_ascii_uppercase(),
                        size: int_attribute("size"),
                        ..Image::default()
                    });
                }
            }
            "new" => self.new = true,
            "previously-shown" => self.previously_shown = true,
            "premiere" => self.premiere = true,
            "episode-num" => {
                if let Some(number) = episode::normalize(attribute("system"), &element.text) {
                    if self.episode_num.is_empty() {
                        self.episode_num = number.value.clone();
                    }
                    self.episode_nums.push(number);
                }
            }
            "url" => {
                let value = text();
                if !value.is_empty() && url::is_valid(&value) {
                    self.urls.push(Url {
                        system: strings::trim(strings::or_empty(attribute("system").unwrap_or(""))).to_lowercase(),
                        value,
                    });
                }
            }
            "date" if self.production_year.is_none() => {
                let value = text();
                if value.len() >= 4 && value.as_bytes()[..4].iter().all(u8::is_ascii_digit) {
                    self.production_year = value[..4].parse().ok();
                }
            }
            // Reads on until the first <value> (anywhere) or a </rating>, skipping what it passes
            "rating" => {
                let mut ahead = cursor + 1;
                while ahead < subtree.nodes.len() {
                    match &subtree.nodes[ahead] {
                        Node::Start(value) if subtree.elements[*value].name == "value" => {
                            self.rating = strings::trim(strings::or_empty(&subtree.elements[*value].text)).to_string();
                            return ahead;
                        }
                        Node::End(name) if name == "rating" => return ahead,
                        _ => ahead += 1,
                    }
                }
                return ahead;
            }
            _ => {}
        }

        cursor
    }
}
