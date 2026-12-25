//! Read-only access to the user's guides (`ctx.epgs`), separate from the EPG a plugin owns
//! (`ctx.epg`).

use std::io::Read;

use quick_xml::{Reader, events::Event};
use serde_json::{Value, json};

use super::host::{Answer, Host};
use crate::models::{Epg, EpgChannel};
use crate::support::storage;

impl Host {
    pub(super) async fn guide_channels(&self, args: &Value) -> Answer {
        let user = self.user()?;
        let id = args["epg_id"].as_i64().ok_or("epgs.channels needs an [epg_id].")?;
        let guide = Epg::query()
            .filter(Epg::id.eq(id) & Epg::user_id.eq(user))
            .first()
            .await
            .map_err(|e| e.to_string())?
            .ok_or("Guide not found.")?;
        let after = args["after_id"].as_i64().unwrap_or(0);
        let limit = args["limit"].as_u64().unwrap_or(1000).clamp(1, 5000);
        let channels = EpgChannel::query()
            .filter(EpgChannel::epg_id.eq(id) & EpgChannel::user_id.eq(user))
            .filter(EpgChannel::id.gt(after))
            .order_by(EpgChannel::id.asc())
            .limit(limit)
            .get()
            .await
            .map_err(|e| e.to_string())?;
        let rows: Vec<Value> = channels
            .into_iter()
            .map(|row| {
                json!({
                    "id": row.id, "channel_id": row.channel_id, "name": row.name,
                    "display_name": row.display_name, "additional_display_names": row.additional_display_names,
                    "lang": row.lang, "icon": row.icon,
                })
            })
            .collect();
        let date = if guide.processing { None } else { xmltv_date(&guide) };
        let mut answer = summary(&guide);
        answer["xmltv_date"] = json!(date);
        answer["channels"] = Value::Array(rows);
        Ok(answer)
    }
}

/// A guide without its source: its URL may hold the provider's login.
pub(super) fn summary(guide: &Epg) -> Value {
    json!({
        "id": guide.id,
        "uuid": guide.uuid,
        "name": guide.name,
        "status": guide.status,
        "processing": guide.processing,
        "synced": guide.synced,
        "is_merged": guide.is_merged.unwrap_or(false),
        "channel_count": guide.channel_count,
    })
}

// The XMLTV generation can differ from the time the editor imported it. Only
// inspect the root element of the editor's local copy, never the provider URL.
fn xmltv_date(guide: &Epg) -> Option<String> {
    let file = std::fs::File::open(storage::local_disk().join(guide.file_path())).ok()?;
    let mut prefix = Vec::new();
    file.take(8192).read_to_end(&mut prefix).ok()?;
    let mut reader = Reader::from_reader(prefix.as_slice());
    loop {
        match reader.read_event().ok()? {
            Event::Start(root) | Event::Empty(root) if root.name().as_ref() == "tv" => {
                let attr = root.try_get_attribute("date").ok()??;
                return Some(attr.value.into_owned());
            }
            Event::Decl(_) | Event::DocType(_) | Event::Comment(_) | Event::PI(_) => {}
            Event::Text(text) if text.as_ref().trim().is_empty() => {}
            _ => return None,
        }
    }
}
