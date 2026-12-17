//! App state and how it reacts to keys and finished registry calls.

use std::collections::HashMap;

use futures::StreamExt;
use ratatui::crossterm::event::{Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use tokio::sync::mpsc::UnboundedSender;
use tokio::task::JoinHandle;

use crate::registry::{Image, Registry};

const CONCURRENCY: usize = 8;

pub enum Msg {
    Input(Event),
    Repos(Result<Vec<String>, String>),
    Tags {
        repo: String,
        result: Result<Vec<String>, String>,
    },
    Image {
        repo: String,
        tag: String,
        result: Result<Image, String>,
    },
    Deleted {
        repo: String,
        tag: String,
        result: Result<String, String>,
    },
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Focus {
    Repos,
    Tags,
    Detail,
}

pub enum Load {
    Idle,
    Loading,
    Ready,
    Failed(String),
}

/// A filterable list: `selected` indexes into the filtered items.
#[derive(Default)]
pub struct Picker {
    pub items: Vec<String>,
    pub filter: String,
    pub selected: usize,
}

impl Picker {
    pub fn visible(&self) -> Vec<&String> {
        let needle = self.filter.to_lowercase();
        self.items
            .iter()
            .filter(|i| i.to_lowercase().contains(&needle))
            .collect()
    }

    pub fn current(&self) -> Option<&String> {
        self.visible().get(self.selected).copied()
    }

    fn set(&mut self, items: Vec<String>) {
        let keep = self.current().cloned();
        self.items = items;
        self.selected = keep
            .and_then(|k| self.visible().iter().position(|i| **i == k))
            .unwrap_or(0);
    }

    fn step(&mut self, delta: isize) {
        let len = self.visible().len();
        if len > 0 {
            self.selected = self.selected.saturating_add_signed(delta).min(len - 1);
        }
    }
}

pub struct App {
    pub registry: Registry,
    tx: UnboundedSender<Msg>,
    pub focus: Focus,
    pub repos: Picker,
    pub repos_load: Load,
    pub repo: Option<String>,
    pub tags: Picker,
    pub tags_load: Load,
    pub images: HashMap<String, Result<Image, String>>,
    pub filtering: bool,
    pub detail_scroll: u16,
    pub confirm_delete: Option<String>,
    pub status: Option<(String, bool)>,
    pub quit: bool,
    image_task: Option<JoinHandle<()>>,
}

impl App {
    pub fn new(registry: Registry, tx: UnboundedSender<Msg>) -> Self {
        let mut app = Self {
            registry,
            tx,
            focus: Focus::Repos,
            repos: Picker::default(),
            repos_load: Load::Idle,
            repo: None,
            tags: Picker::default(),
            tags_load: Load::Idle,
            images: HashMap::new(),
            filtering: false,
            detail_scroll: 0,
            confirm_delete: None,
            status: None,
            quit: false,
            image_task: None,
        };
        app.load_repos();
        app
    }

    pub fn current_image(&self) -> Option<&Result<Image, String>> {
        self.images.get(self.tags.current()?)
    }

    pub fn update(&mut self, msg: Msg) {
        match msg {
            Msg::Input(Event::Key(key)) if key.kind != KeyEventKind::Release => self.on_key(key),
            Msg::Input(_) => {}
            Msg::Repos(result) => match result {
                Ok(repos) => {
                    self.repos_load = Load::Ready;
                    self.repos.set(repos);
                }
                Err(e) => self.repos_load = Load::Failed(e),
            },
            Msg::Tags { repo, result } if self.repo.as_ref() == Some(&repo) => match result {
                Ok(tags) => {
                    self.tags_load = Load::Ready;
                    self.tags.set(tags.clone());
                    self.load_images(repo, tags);
                }
                Err(e) => self.tags_load = Load::Failed(e),
            },
            Msg::Image { repo, tag, result } if self.repo.as_ref() == Some(&repo) => {
                self.images.insert(tag, result);
            }
            Msg::Deleted { repo, tag, result } => match result {
                Ok(digest) => {
                    self.status = Some((
                        format!("Deleted {repo}:{tag} ({})", short_digest(&digest)),
                        false,
                    ));
                    if self.repo.as_ref() == Some(&repo) {
                        // Every tag on the same digest is gone too.
                        let gone = |t: &String| {
                            *t == tag
                                || matches!(self.images.get(t), Some(Ok(i)) if i.digest == digest)
                        };
                        let left: Vec<String> = self
                            .tags
                            .items
                            .iter()
                            .filter(|t| !gone(t))
                            .cloned()
                            .collect();
                        self.tags.set(left);
                    }
                }
                Err(e) => self.status = Some((format!("Delete failed: {e}"), true)),
            },
            Msg::Tags { .. } | Msg::Image { .. } => {}
        }
    }

    fn on_key(&mut self, key: KeyEvent) {
        if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('c') {
            self.quit = true;
            return;
        }
        if let Some(tag) = self.confirm_delete.take() {
            if matches!(key.code, KeyCode::Char('y' | 'Y')) {
                self.delete(tag);
            }
            return;
        }
        if self.filtering {
            self.on_filter_key(key);
            return;
        }
        self.status = None;

        match key.code {
            KeyCode::Char('q') => self.quit = true,
            KeyCode::Char('r') => self.refresh(),
            KeyCode::Tab => self.focus_next(),
            KeyCode::BackTab | KeyCode::Left | KeyCode::Char('h') => self.focus_back(),
            KeyCode::Esc => {
                if let Some(p) = self.picker_mut().filter(|p| !p.filter.is_empty()) {
                    p.filter.clear();
                    p.selected = 0;
                } else {
                    self.focus_back();
                }
            }
            KeyCode::Char('/') if self.focus != Focus::Detail => self.filtering = true,
            KeyCode::Down | KeyCode::Char('j') => self.scroll(1),
            KeyCode::Up | KeyCode::Char('k') => self.scroll(-1),
            KeyCode::PageDown => self.scroll(10),
            KeyCode::PageUp => self.scroll(-10),
            KeyCode::Home | KeyCode::Char('g') => self.scroll(-isize::MAX / 2),
            KeyCode::End | KeyCode::Char('G') => self.scroll(isize::MAX / 2),
            KeyCode::Enter | KeyCode::Right | KeyCode::Char('l') => self.open(),
            KeyCode::Char('d') if self.focus != Focus::Repos => {
                self.confirm_delete = self.tags.current().cloned();
            }
            _ => {}
        }
    }

    fn on_filter_key(&mut self, key: KeyEvent) {
        let Some(picker) = self.picker_mut() else {
            self.filtering = false;
            return;
        };
        match key.code {
            KeyCode::Esc => {
                picker.filter.clear();
                self.filtering = false;
            }
            KeyCode::Enter | KeyCode::Down | KeyCode::Up => self.filtering = false,
            KeyCode::Backspace => {
                picker.filter.pop();
            }
            KeyCode::Char(c) => picker.filter.push(c),
            _ => return,
        }
        if let Some(p) = self.picker_mut() {
            p.selected = 0;
        }
        self.detail_scroll = 0;
    }

    fn picker_mut(&mut self) -> Option<&mut Picker> {
        match self.focus {
            Focus::Repos => Some(&mut self.repos),
            Focus::Tags => Some(&mut self.tags),
            Focus::Detail => None,
        }
    }

    fn scroll(&mut self, delta: isize) {
        match self.focus {
            Focus::Repos => self.repos.step(delta),
            Focus::Tags => {
                self.tags.step(delta);
                self.detail_scroll = 0;
            }
            Focus::Detail => {
                self.detail_scroll =
                    (self.detail_scroll as isize + delta).clamp(0, u16::MAX as isize) as u16;
            }
        }
    }

    fn open(&mut self) {
        match self.focus {
            Focus::Repos => {
                let Some(repo) = self.repos.current().cloned() else {
                    return;
                };
                if self.repo.as_ref() != Some(&repo) {
                    self.repo = Some(repo);
                    self.tags = Picker::default();
                    self.load_tags();
                }
                self.focus = Focus::Tags;
            }
            Focus::Tags if self.tags.current().is_some() => self.focus = Focus::Detail,
            _ => {}
        }
    }

    fn focus_next(&mut self) {
        self.focus = match self.focus {
            Focus::Repos if self.repo.is_some() => Focus::Tags,
            Focus::Tags if self.tags.current().is_some() => Focus::Detail,
            Focus::Repos | Focus::Tags => self.focus,
            Focus::Detail => Focus::Repos,
        };
    }

    fn focus_back(&mut self) {
        self.focus = match self.focus {
            Focus::Detail => Focus::Tags,
            _ => Focus::Repos,
        };
    }

    fn refresh(&mut self) {
        self.load_repos();
        if self.repo.is_some() {
            self.load_tags();
        }
        self.status = Some(("Refreshing…".into(), false));
    }

    fn load_repos(&mut self) {
        self.repos_load = Load::Loading;
        let (registry, tx) = (self.registry.clone(), self.tx.clone());
        tokio::spawn(async move {
            let result = registry.repositories().await.map_err(|e| e.to_string());
            let _ = tx.send(Msg::Repos(result));
        });
    }

    fn load_tags(&mut self) {
        let Some(repo) = self.repo.clone() else {
            return;
        };
        if let Some(task) = self.image_task.take() {
            task.abort();
        }
        self.images.clear();
        self.tags_load = Load::Loading;
        let (registry, tx) = (self.registry.clone(), self.tx.clone());
        tokio::spawn(async move {
            let result = registry.tags(&repo).await.map_err(|e| e.to_string());
            let _ = tx.send(Msg::Tags { repo, result });
        });
    }

    fn load_images(&mut self, repo: String, tags: Vec<String>) {
        let (registry, tx) = (self.registry.clone(), self.tx.clone());
        self.image_task = Some(tokio::spawn(async move {
            futures::stream::iter(tags)
                .map(|tag| {
                    let (registry, repo) = (registry.clone(), repo.clone());
                    async move {
                        let result = registry.image(&repo, &tag).await.map_err(|e| e.to_string());
                        Msg::Image { repo, tag, result }
                    }
                })
                .buffer_unordered(CONCURRENCY)
                .for_each(|msg| {
                    let _ = tx.send(msg);
                    async {}
                })
                .await;
        }));
    }

    fn delete(&mut self, tag: String) {
        let Some(repo) = self.repo.clone() else {
            return;
        };
        self.status = Some((format!("Deleting {repo}:{tag}…"), false));
        let (registry, tx) = (self.registry.clone(), self.tx.clone());
        tokio::spawn(async move {
            let result = registry
                .delete_tag(&repo, &tag)
                .await
                .map_err(|e| e.to_string());
            let _ = tx.send(Msg::Deleted { repo, tag, result });
        });
    }
}

pub fn short_digest(digest: &str) -> &str {
    let hex = digest.split_once(':').map_or(digest, |(_, h)| h);
    &hex[..hex.len().min(12)]
}
