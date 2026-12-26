use super::{decode, INVALID, MODEL_LIMIT};
#[cfg(test)]
use super::{Check, Route};
use anyhow::{ensure, Result};
use serde::{
    de::{value::MapAccessDeserializer, Error, IgnoredAny, MapAccess, Visitor},
    Deserialize, Deserializer,
};
use serde_json::{json, Value};
use std::{collections::BTreeMap, fmt, marker::PhantomData};

pub(super) struct Object<T>(pub(super) T);

impl<'de, T: Deserialize<'de>> Deserialize<'de> for Object<T> {
    fn deserialize<D: Deserializer<'de>>(de: D) -> Result<Self, D::Error> {
        struct MapOnly<T>(PhantomData<T>);
        impl<'de, T: Deserialize<'de>> Visitor<'de> for MapOnly<T> {
            type Value = Object<T>;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("an object")
            }

            fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<Self::Value, A::Error> {
                T::deserialize(MapAccessDeserializer::new(map)).map(Object)
            }
        }
        de.deserialize_map(MapOnly::<T>(PhantomData))
    }
}

#[derive(Deserialize)]
struct Catalog {
    #[serde(deserialize_with = "entries")]
    models: Vec<Value>,
    error: Option<IgnoredAny>,
}

#[derive(Deserialize)]
struct Flags {
    #[serde(rename = "isInternal", default)]
    internal: bool,
    #[serde(rename = "isHidden", default)]
    hidden: bool,
    #[serde(rename = "isPublic")]
    public: Option<bool>,
    visibility: Option<String>,
    error: Option<IgnoredAny>,
    #[serde(rename = "$serde_json::private::Number")]
    number: Option<IgnoredAny>,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum Model {
    Record(Object<Flags>),
    Other(IgnoredAny),
}

impl Model {
    fn visible(self) -> bool {
        matches!(
            self,
            Self::Record(Object(Flags {
                internal: false,
                hidden: false,
                public: None | Some(true),
                visibility,
                error: None,
                number: None,
            })) if visibility.as_deref().is_none_or(|v| v.eq_ignore_ascii_case("public"))
        )
    }
}

pub(crate) fn supported(name: &str) -> bool {
    name.len() <= 300
        && name.strip_prefix("gemini-").is_some_and(|rest| {
            rest.as_bytes()
                .first()
                .is_some_and(u8::is_ascii_alphanumeric)
                && rest
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
        })
        && variant1_runtime::display::text(&name.into(), name.len(), false) == name
}

fn entries<'de, D: Deserializer<'de>>(de: D) -> Result<Vec<Value>, D::Error> {
    struct Entries;
    impl<'de> Visitor<'de> for Entries {
        type Value = Vec<Value>;

        fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.write_str("a bounded Google model map")
        }

        fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Vec<Value>, A::Error> {
            let mut seen = BTreeMap::new();
            let mut count = 0;
            while let Some(name) = map.next_key::<String>()? {
                count += 1;
                if count > 4096 {
                    return Err(A::Error::custom(INVALID));
                }
                if !supported(&name) {
                    map.next_value::<IgnoredAny>()?;
                    continue;
                }
                let visible = map.next_value::<Model>()?.visible();
                if seen.insert(name, visible).is_some() {
                    return Err(A::Error::custom(INVALID));
                }
            }
            Ok(seen
                .into_iter()
                .filter(|(_, visible)| *visible)
                .map(|(name, _)| json!({"id":name}))
                .collect())
        }
    }
    de.deserialize_map(Entries)
}

pub(crate) fn parse(data: &[u8]) -> Result<Vec<Value>> {
    ensure!(data.len() <= MODEL_LIMIT, INVALID);
    let listing: Catalog = decode(data)?;
    ensure!(
        listing.error.is_none() && (1..=500).contains(&listing.models.len()),
        INVALID
    );
    Ok(listing.models)
}

#[cfg(test)]
impl<F: Fn() -> bool + Send> Check<'_, F> {
    pub(super) async fn list(&mut self) -> Result<Vec<Value>> {
        let data = self.request(Route::Models).await?;
        let rows = parse(&data)?;
        ensure!(
            rows.iter().all(|row| row["id"]
                .as_str()
                .is_some_and(|id| !id.contains(self.access))),
            INVALID
        );
        self.current()?;
        Ok(rows)
    }
}
