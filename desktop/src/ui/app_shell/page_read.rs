//! One slot per independently rendered result, owned by its window or list.
//! No completed values, global URL map, or waiting for unrelated reads.
use super::{ActivePage, SettingsTab, TaskFilter};

pub(super) type Target = (u64, u64);

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Intent {
    Read,
    Changed, // event: one follow-up read after the current snapshot
    Reload,  // write completed: never accept the older snapshot
}

pub(super) struct PageRead<K> {
    key: Option<K>,
    ticket: u64,
    dirty: bool,
}

impl<K> Default for PageRead<K> {
    fn default() -> Self {
        Self {
            key: None,
            ticket: 0,
            dirty: false,
        }
    }
}

impl<K: Eq> PageRead<K> {
    pub(super) fn begin(&mut self, key: K, intent: Intent) -> Option<u64> {
        if intent != Intent::Reload && self.key.as_ref() == Some(&key) {
            self.dirty |= intent == Intent::Changed;
            return None;
        }
        self.key = Some(key);
        self.dirty = false;
        self.ticket = self.ticket.wrapping_add(1);
        Some(self.ticket)
    }

    // None means a superseded result. A late completion must not clear a newer read.
    pub(super) fn finish(&mut self, ticket: u64) -> Option<bool> {
        if self.ticket != ticket {
            return None;
        }
        self.key.take()?;
        Some(std::mem::take(&mut self.dirty))
    }
}

// TaskListScope (including project ID) owns this slot. Cursor requests use the
// separate loading_more branch and never participate in first-page reuse.
#[derive(Clone, PartialEq, Eq)]
pub(super) struct ListKey {
    pub target: Target,
    pub filter: TaskFilter,
    pub query: String,
    pub expanded: bool,
    pub limit: Option<usize>,
}

#[derive(Clone, PartialEq, Eq)]
pub(super) struct ViewKey {
    pub target: Target,
    pub page: ActivePage,
    pub tab: Option<SettingsTab>,
    pub epoch: u64,
    pub project: String,
    pub session: String,
}

pub(super) type DetailRead = PageRead<(Target, String)>;

#[derive(Default)]
pub(super) struct Reads {
    pub questions: PageRead<Target>,
    pub settings: PageRead<ViewKey>,
    pub remote_status: PageRead<ViewKey>,
    pub detail: DetailRead,
    pub run: PageRead<(Target, String, u64)>,
    pub projects: PageRead<ViewKey>,
    pub models: PageRead<(ViewKey, Option<String>)>,
    pub workspace: PageRead<ViewKey>,
    pub git: PageRead<ViewKey>,
    pub sides: PageRead<ViewKey>,
    pub memories: PageRead<(ViewKey, bool)>,
    pub schedules: PageRead<ViewKey>,
    pub feishu_bind: PageRead<ViewKey>,
    pub feishu_status: PageRead<ViewKey>,
    pub weixin_status: PageRead<ViewKey>,
}

// Management tabs used to await the slowest of five unrelated requests. Give
// each field its own lifetime, including the follow-up for that field alone.
macro_rules! management_field {
    ($load:ident, $field:ident, $get:ident) => {
        pub(super) fn $load(&mut self, intent: Intent, cx: &mut gpui::Context<Self>) {
            let key = self.view_key();
            let target = key.target;
            let Some(ticket) = self.reads.$field.begin(key, intent) else {
                return;
            };
            let api = self.api.clone();
            let task = self.rt.spawn(async move { api.$get().await });
            cx.spawn(async move |this, cx| {
                let result = task.await;
                let _ = this.update(cx, |this, cx| {
                    let Some(dirty) = this.reads.$field.finish(ticket) else {
                        return;
                    };
                    if this.api.read_generation() != target {
                        return;
                    }
                    if let Ok(Ok(value)) = result
                        && this.$field != value
                    {
                        this.$field = value;
                        this.notify_if_visible(cx);
                    }
                    if dirty {
                        if this.window_visible {
                            this.$load(Intent::Read, cx);
                        } else {
                            this.hidden_refresh_mgmt = true;
                        }
                    }
                });
            })
            .detach();
        }
    };
}

impl super::TukaApp {
    management_field!(load_remote_status, remote_status, get_remote_status);
    management_field!(load_schedules, schedules, list_schedules);
    management_field!(load_feishu_bind, feishu_bind, get_feishu_bind);
    management_field!(load_feishu_status, feishu_status, get_feishu_status);
    management_field!(load_weixin_status, weixin_status, get_weixin_status);

    pub(super) fn load_management_tabs(&mut self, intent: Intent, cx: &mut gpui::Context<Self>) {
        self.load_schedules(intent, cx);
        self.load_memories(intent, true, cx);
        self.load_channel_status(intent, cx);
    }

    pub(super) fn load_channel_status(&mut self, intent: Intent, cx: &mut gpui::Context<Self>) {
        self.load_feishu_bind(intent, cx);
        self.load_feishu_status(intent, cx);
        self.load_weixin_status(intent, cx);
    }
}

#[cfg(test)]
mod tests {
    use super::super::{TaskList, TaskListScope};
    use super::*;
    use std::collections::HashMap;

    #[test]
    fn groups_and_windows_do_not_wait_for_a_slow_group() {
        let key = ListKey {
            target: (1, 0),
            filter: TaskFilter::Active,
            query: String::new(),
            expanded: false,
            limit: Some(10),
        };
        let mut lists = HashMap::<_, TaskList>::new();
        for scope in [
            TaskListScope::Project("a".into()),
            TaskListScope::Project("b".into()),
            TaskListScope::Project(String::new()),
            TaskListScope::Global,
            TaskListScope::Pinned,
            TaskListScope::Unread,
            TaskListScope::Search,
        ] {
            let slot = &mut lists.entry(scope).or_default().first_page;
            assert_eq!(slot.begin(key.clone(), Intent::Read), Some(1));
            assert_eq!(slot.begin(key.clone(), Intent::Read), None);
        }
        let mut other = TaskList::default();
        assert_eq!(other.first_page.begin(key.clone(), Intent::Read), Some(1));
        let fast = &mut lists
            .get_mut(&TaskListScope::Project("b".into()))
            .unwrap()
            .first_page;
        for _ in 0..20 {
            assert_eq!(fast.begin(key.clone(), Intent::Changed), None);
        }
        assert_eq!(fast.finish(1), Some(true));
        assert_eq!(fast.begin(key.clone(), Intent::Read), Some(2));
        assert_eq!(fast.finish(2), Some(false));
        assert_eq!(fast.begin(key, Intent::Read), Some(3));
        for (_, mut list) in lists {
            if list.first_page.ticket == 1 {
                assert_eq!(list.first_page.finish(1), Some(false));
            }
        }
    }

    #[test]
    fn changed_query_or_write_supersedes_without_consuming_a_newer_invalidation() {
        let mut slot = PageRead::default();
        let base = ListKey {
            target: (0, 1),
            filter: TaskFilter::Active,
            query: "a".into(),
            expanded: false,
            limit: Some(15),
        };
        for key in [
            ListKey {
                target: (1, 1),
                ..base.clone()
            },
            ListKey {
                target: (0, 2),
                ..base.clone()
            },
            ListKey {
                filter: TaskFilter::Archived,
                ..base.clone()
            },
            ListKey {
                query: "b".into(),
                ..base.clone()
            },
            ListKey {
                expanded: true,
                ..base.clone()
            },
            ListKey {
                limit: Some(30),
                ..base.clone()
            },
        ] {
            let old = slot.begin(base.clone(), Intent::Read).unwrap();
            let next = slot.begin(key.clone(), Intent::Read).unwrap();
            let write = slot.begin(key.clone(), Intent::Reload).unwrap();
            assert_eq!(slot.begin(key, Intent::Changed), None);
            assert_eq!(slot.finish(next), None);
            assert_eq!(slot.finish(old), None);
            assert_eq!(slot.finish(write), Some(true));
        }
    }

    #[test]
    fn page_roles_and_chat_epochs_are_distinct() {
        let mut reads = Reads::default();
        let key = ViewKey {
            target: (1, 0),
            page: ActivePage::Chat,
            tab: None,
            epoch: 1,
            project: "p".into(),
            session: "s".into(),
        };
        let settings = reads.settings.begin(key.clone(), Intent::Read).unwrap();
        let remote = reads
            .remote_status
            .begin(key.clone(), Intent::Read)
            .unwrap();
        assert_eq!(reads.settings.begin(key.clone(), Intent::Changed), None);
        assert_eq!(reads.remote_status.finish(remote), Some(false));
        assert_eq!(reads.settings.finish(settings), Some(true));
        assert!(reads.workspace.begin(key.clone(), Intent::Read).is_some());
        assert!(reads.git.begin(key.clone(), Intent::Read).is_some());
        assert!(reads.sides.begin(key.clone(), Intent::Read).is_some());
        assert!(
            reads
                .models
                .begin((key.clone(), Some("side".into())), Intent::Read)
                .is_some()
        );
        assert!(reads.feishu_bind.begin(key.clone(), Intent::Read).is_some());
        assert!(reads.schedules.begin(key.clone(), Intent::Read).is_some());
        assert_eq!(reads.schedules.finish(1), Some(false));
        assert_eq!(reads.feishu_bind.begin(key.clone(), Intent::Read), None);
        for other in [
            ViewKey {
                session: "s2".into(),
                ..key.clone()
            },
            ViewKey {
                project: "q".into(),
                ..key.clone()
            },
            ViewKey {
                epoch: 2,
                ..key.clone()
            },
            ViewKey {
                page: ActivePage::Settings,
                tab: Some(SettingsTab::Models),
                ..key.clone()
            },
        ] {
            assert!(
                reads
                    .models
                    .begin((key.clone(), None), Intent::Read)
                    .is_some()
            );
            assert!(reads.models.begin((other, None), Intent::Read).is_some());
        }
    }
}
