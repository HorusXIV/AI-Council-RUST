//! Python module: `documents/ocr.py`.
//!
//! Asks an OCR model of FHNW to read the picture of a page.

use std::fmt;
use std::rc::Rc;
use std::str::FromStr;

use async_trait::async_trait;
use base64::Engine as _;
use serde::de::{self, Deserializer};
use serde::{Deserialize, Serialize, Serializer};
use serde_json::json;

use crate::compat;
use crate::direct::{AskOptions, Direct, DirectError};

/// The questions that the model GLM-OCR was trained with.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum What {
    Text,
    Table,
    Formula,
}

impl What {
    pub const ALL: &'static [Self] = &[Self::Text, Self::Table, Self::Formula];

    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Text => "Text Recognition:",
            Self::Table => "Table Recognition:",
            Self::Formula => "Formula Recognition:",
        }
    }
}

impl fmt::Display for What {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.as_str())
    }
}

impl FromStr for What {
    type Err = String;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value {
            "Text Recognition:" => Ok(Self::Text),
            "Table Recognition:" => Ok(Self::Table),
            "Formula Recognition:" => Ok(Self::Formula),
            _ => Err(format!("{} is not a valid What", compat::repr_str(value))),
        }
    }
}

impl Serialize for What {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(self.as_str())
    }
}

impl<'de> Deserialize<'de> for What {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let value = String::deserialize(deserializer)?;
        Self::from_str(&value).map_err(de::Error::custom)
    }
}

#[async_trait(?Send)]
pub trait PictureReader {
    async fn read(&self, png: &[u8]) -> Result<String, DirectError>;
}

pub struct Ocr {
    pub direct: Rc<Direct>,
    pub model: String,
}

impl Ocr {
    pub fn new(direct: Rc<Direct>, model: impl Into<String>) -> Self {
        Ocr {
            direct,
            model: model.into(),
        }
    }

    /// The text on the picture, "" if there is none. DirectError if nobody could read it.
    pub async fn read(&self, png: &[u8], what: Option<What>) -> Result<String, DirectError> {
        let encoded = base64::engine::general_purpose::STANDARD.encode(png);
        let picture = json!({
            "url": format!("data:image/png;base64,{encoded}"),
        });
        let content = json!([
            {"type": "image_url", "image_url": picture},
            {"type": "text", "text": what.unwrap_or(What::Text)},
        ]);
        self.direct
            .ask(&self.model, content, AskOptions::default())
            .await
    }
}

#[async_trait(?Send)]
impl PictureReader for Ocr {
    async fn read(&self, png: &[u8]) -> Result<String, DirectError> {
        Ocr::read(self, png, None).await
    }
}
