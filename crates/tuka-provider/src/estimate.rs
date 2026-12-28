//! Count the normalized provider projection. A small digest cache contains
//! counts only. Neither tool data nor private response items are retained.
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{collections::HashMap, sync::Mutex};
use tuka_runtime::{Error, Result};

#[derive(Default)]
pub(crate) struct Counter(Mutex<HashMap<[u8; 32], u64>>);

impl Counter {
    fn text(&self, text: &str) -> u64 {
        if text.is_empty() {
            return 0;
        }
        let key: [u8; 32] = Sha256::digest(text.as_bytes()).into();
        if let Ok(cache) = self.0.lock()
            && let Some(n) = cache.get(&key)
        {
            return *n;
        }
        let mut remaining = text;
        let mut total = 0;
        while !remaining.is_empty() {
            // Bound the work for a single tokenization of an unbroken
            // string, e.g. minified output from a command.
            let split = remaining.floor_char_boundary(remaining.len().min(8192));
            let (chunk, rest) = remaining.split_at(split);
            total += tiktoken_rs::o200k_base_singleton().count_ordinary(chunk) as u64;
            remaining = rest;
        }
        if let Ok(mut cache) = self.0.lock() {
            if cache.len() >= 2048 {
                cache.clear()
            }
            cache.insert(key, total);
        }
        total
    }

    fn json(&self, v: &Value) -> Result<u64> {
        Ok(self.text(&serde_json::to_string(v).map_err(|_| Error::Input)?))
    }

    fn part(&self, v: &Value, reserve: &mut u64) -> Result<u64> {
        match v {
            Value::Null => Ok(0),
            Value::Array(items) => items
                .iter()
                .try_fold(0, |n, v| Ok(n + self.part(v, reserve)?)),
            Value::String(s) => Ok(self.text(s)),
            Value::Object(fields) => {
                match v["type"].as_str() {
                    Some("image_url" | "input_image") => {
                        *reserve += 2048;
                        return Ok(0);
                    }
                    Some("input_file") => {
                        *reserve += 8192;
                        return Ok(0);
                    }
                    _ => (),
                }
                let mut n = 4;
                for (name, value) in fields {
                    match name.as_str() {
                        "inlineData" | "fileData" => {
                            *reserve += if value["mimeType"]
                                .as_str()
                                .is_some_and(|m| m.starts_with("image/"))
                            {
                                2048
                            } else {
                                8192
                            }
                        }
                        "encrypted_content" | "thought_signature" | "thoughtSignature" => {
                            *reserve += 128
                        }
                        // Arguments and arbitrary tool output are opaque JSON.
                        // Do not let a nested key such as "type":"input_image"
                        // disguise plain text as a media reserve.
                        "args" | "response" | "arguments" if !value.is_string() => {
                            n += self.json(value)?
                        }
                        _ => n += self.part(value, reserve)?,
                    }
                }
                Ok(n)
            }
            _ => self.json(v),
        }
    }
    pub fn estimate(&self, body: &Value) -> Result<(u64, u64)> {
        let mut local = 8;
        let mut reserve = 0;
        if let Some(tools) = body.get("tools") {
            local += self.json(tools)?
        }
        for key in ["systemInstruction", "messages", "input", "contents"] {
            if let Some(v) = body.get(key) {
                local += self.part(v, &mut reserve)?
            }
        }
        Ok((local + reserve, local + reserve + 32.max(local / 20)))
    }
}
