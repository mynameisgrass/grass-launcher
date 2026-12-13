use crate::models::{base_data_dir, UiEvent};
use eframe::egui::{self, ColorImage, TextureHandle, TextureId, TextureOptions};
use image::imageops::FilterType;
use reqwest::Client;
use sha1::{Digest, Sha1};
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use tokio::sync::mpsc::UnboundedSender;

pub enum LocalImageSource {
    Bytes(Vec<u8>),
    File(PathBuf),
}

#[derive(Default)]
pub struct TextureCache {
    handles: HashMap<String, TextureHandle>,
    pending: HashSet<String>,
    failed: HashSet<String>,
}

impl TextureCache {
    pub fn has_pending(&self) -> bool {
        !self.pending.is_empty()
    }

    pub fn get_url(
        &mut self,
        ctx: &egui::Context,
        client: &Client,
        rt: &tokio::runtime::Handle,
        tx: &UnboundedSender<UiEvent>,
        url: &str,
        max_dim: u32,
    ) -> Option<TextureId> {
        let key = format!("url:{}", url);
        if let Some(h) = self.handles.get(&key) {
            return Some(h.id());
        }
        if self.pending.contains(&key) || self.failed.contains(&key) {
            return None;
        }
        self.pending.insert(key.clone());

        let ctx_owned = ctx.clone();
        let url_owned = url.to_string();
        let client_owned = client.clone();
        let tx_owned = tx.clone();

        rt.spawn(async move {
            let cache_dir = base_data_dir().join("cache").join("icons");
            let _ = tokio::fs::create_dir_all(&cache_dir).await;
            let hash = hex::encode(Sha1::digest(url_owned.as_bytes()));
            let cache_path = cache_dir.join(format!("{}.bin", hash));

            let raw_bytes = if let Ok(cached) = tokio::fs::read(&cache_path).await {
                if !cached.is_empty() {
                    Some(cached)
                } else {
                    None
                }
            } else {
                None
            };

            let bytes = match raw_bytes {
                Some(b) => b,
                None => match client_owned.get(&url_owned).send().await {
                    Ok(resp) if resp.status().is_success() => match resp.bytes().await {
                        Ok(b) => {
                            let vec = b.to_vec();
                            let _ = tokio::fs::write(&cache_path, &vec).await;
                            vec
                        }
                        Err(_) => {
                            let _ = tx_owned.send(UiEvent::TextureFailed(key));
                            ctx_owned.request_repaint();
                            return;
                        }
                    },
                    _ => {
                        let _ = tx_owned.send(UiEvent::TextureFailed(key));
                        ctx_owned.request_repaint();
                        return;
                    }
                },
            };

            decode_and_send(&bytes, key, max_dim, &tx_owned);
            ctx_owned.request_repaint();
        });

        None
    }

    pub fn get_local(
        &mut self,
        ctx: &egui::Context,
        rt: &tokio::runtime::Handle,
        tx: &UnboundedSender<UiEvent>,
        key: &str,
        src: LocalImageSource,
        max_dim: u32,
    ) -> Option<TextureId> {
        if let Some(h) = self.handles.get(key) {
            return Some(h.id());
        }
        if self.pending.contains(key) || self.failed.contains(key) {
            return None;
        }
        self.pending.insert(key.to_string());

        let ctx_owned = ctx.clone();
        let key_owned = key.to_string();
        let tx_owned = tx.clone();
        rt.spawn_blocking(move || {
            let bytes = match src {
                LocalImageSource::Bytes(b) => b,
                LocalImageSource::File(p) => match std::fs::read(&p) {
                    Ok(b) => b,
                    Err(_) => {
                        let _ = tx_owned.send(UiEvent::TextureFailed(key_owned));
                        ctx_owned.request_repaint();
                        return;
                    }
                },
            };
            decode_and_send(&bytes, key_owned, max_dim, &tx_owned);
            ctx_owned.request_repaint();
        });

        None
    }

    pub fn on_ready(&mut self, ctx: &egui::Context, key: String, width: usize, height: usize, rgba: Vec<u8>) {
        self.pending.remove(&key);
        let img = ColorImage::from_rgba_unmultiplied([width, height], &rgba);
        let handle = ctx.load_texture(key.clone(), img, TextureOptions::LINEAR);
        self.handles.insert(key, handle);
        ctx.request_repaint();
    }

    pub fn on_failed(&mut self, key: String) {
        self.pending.remove(&key);
        self.failed.insert(key);
    }
}

fn decode_and_send(bytes: &[u8], key: String, max_dim: u32, tx: &UnboundedSender<UiEvent>) {
    let Ok(mut img) = image::load_from_memory(bytes) else {
        let _ = tx.send(UiEvent::TextureFailed(key));
        return;
    };
    if img.width() > max_dim || img.height() > max_dim {
        img = img.resize(max_dim, max_dim, FilterType::Triangle);
    }
    let rgba = img.to_rgba8();
    let width = rgba.width() as usize;
    let height = rgba.height() as usize;
    let _ = tx.send(UiEvent::TextureReady {
        key,
        width,
        height,
        rgba: rgba.into_raw(),
    });
}
