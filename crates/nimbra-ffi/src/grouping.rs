//! `Engine`: a mailbox's conversations grouped by sender (`nimbra_core::grouping`).

use std::collections::HashMap;

use nimbra_core::{grouping, listing};

use crate::engine::{Engine, locked};
use crate::error::Result;
use crate::mailboxes::every_view;
use crate::types::*;

/// The conversations with one person or service, which share a row.
#[derive(Clone, Debug, PartialEq, uniffi::Record)]
pub struct SenderGroup {
    /// The address they are all with, in lower case.
    pub sender: String,
    /// Two or more, newest first.
    pub threads: Vec<ThreadRow>,
}

/// Which conversations a group counts.
#[derive(Clone, Copy, Debug, Default, PartialEq, uniffi::Record)]
pub struct GroupOptions {
    /// Only the unread ones (the Unread filter).
    pub unread_only: bool,
    /// Not the starred ones, which keep rows of their own (Starred first).
    pub starred_apart: bool,
}

impl From<GroupOptions> for grouping::GroupOptions {
    fn from(options: GroupOptions) -> Self {
        Self {
            unread_only: options.unread_only,
            starred_apart: options.starred_apart,
        }
    }
}

#[uniffi::export]
impl Engine {
    /// The groups of two or more among a mailbox's kept conversations, those with the newest
    /// first: the conversations whose every address, the account's own aside, is the same one.
    /// `account_id: None`: every account's mailbox (All inboxes and its mailboxes), as
    /// `cached_every_mailbox` lists it; not for a label. Sent, Drafts, Snoozed, Reminders
    /// and Starred are not grouped, so they have none. With `Preferences::conversations`
    /// off there are none either, as messages are not kept: `sender_groups_of`. Disk.
    pub fn sender_groups(
        &self,
        account_id: Option<String>,
        mailbox: Mailbox,
        options: GroupOptions,
    ) -> Result<Vec<SenderGroup>> {
        let view = match account_id {
            Some(_) => mailbox.view().0,
            None => every_view(&mailbox)?,
        };
        if !grouping::groups_senders(view) || !locked(&self.settings).conversations {
            return Ok(Vec::new());
        }
        let rows = match &account_id {
            Some(id) => {
                let open = self.connect(id)?;
                listing::stored(&open.store, view, mailbox.view().1)
            }
            None => {
                let mut accounts = self.listed_accounts();
                accounts.retain(|account| self.lists_in_every(view, account));
                self.kept_rows(view.base(), &accounts)
            }
        };
        // Whom each is with, from the whole row: a `ThreadRow` no longer says to whom the
        // latest message was written.
        let own = self.own_addresses();
        let entries: HashMap<(Option<String>, String), String> = rows
            .iter()
            .filter_map(|row| {
                let account = row.account.as_ref().or(account_id.as_ref())?;
                let entry = grouping::entry_of(row, own.get(account)?)?;
                Some(((row.account.clone(), row.id.clone()?), entry))
            })
            .collect();
        let listed = match account_id {
            Some(_) => rows.iter().map(ThreadRow::from).collect(),
            None => self.combined(view, rows).0,
        };
        let listed = self.shown_rows(account_id.as_deref(), view, listed);
        Ok(grouped(
            options,
            listed.into_iter().filter_map(|row| {
                let entry = entries.get(&(row.account_id.clone(), row.id.clone()))?;
                Some((entry.clone(), row))
            }),
        ))
    }

    /// `sender_groups` of the `rows` the app lists in `mailbox`, newest first: the message
    /// rows of a list with conversations off (`messages_page`). Each row is the account's it
    /// names (`ThreadRow::account_id`), else `account_id`'s. Memory only.
    pub fn sender_groups_of(
        &self,
        account_id: Option<String>,
        mailbox: Mailbox,
        options: GroupOptions,
        rows: Vec<ThreadRow>,
    ) -> Vec<SenderGroup> {
        if !grouping::groups_senders(mailbox.view().0) {
            return Vec::new();
        }
        let own = self.own_addresses();
        grouped(
            options,
            rows.into_iter().filter_map(|row| {
                let account = row.account_id.as_ref().or(account_id.as_ref())?;
                let entry = grouping::entry_among(
                    row.sender_address
                        .as_deref()
                        .into_iter()
                        .chain(row.senders.iter().map(|p| p.address.as_str())),
                    row.recipients.iter().map(|p| p.address.as_str()),
                    own.get(account)?,
                )?;
                Some((entry, row))
            }),
        )
    }
}

impl Engine {
    /// Each account's addresses, its own and its aliases, by its id. Memory only.
    fn own_addresses(&self) -> HashMap<String, Vec<String>> {
        let settings = locked(&self.settings);
        let accounts = settings.accounts.iter();
        accounts
            .map(|account| {
                let own = account.addresses().into_iter().map(String::from);
                (account.id.clone(), own.collect())
            })
            .collect()
    }
}

/// The groups among `rows`, each with whom it is with, of those `options` count.
fn grouped(
    options: GroupOptions,
    rows: impl Iterator<Item = (String, ThreadRow)>,
) -> Vec<SenderGroup> {
    let counted = grouping::GroupOptions::from(options);
    let rows = rows.filter(|(_, row)| counted.takes(row.unread, row.starred));
    grouping::groups(rows)
        .into_iter()
        .map(|(sender, threads)| SenderGroup { sender, threads })
        .collect()
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use nimbra_core::mail::{self, Summary};
    use nimbra_core::settings::{Alias, Settings};
    use nimbra_core::store::Store;
    use nimbra_core::testing::Fake;

    use super::*;
    use crate::engine::Open;
    use crate::engine::tests::{engine_over, imap_account};

    const INBOX: &[&str] = &["INBOX"];

    /// An engine of its own with an account for each of `emails` (ids "a0", "a1", ...), so
    /// that no other test's mail is among them.
    fn engine_with(emails: &[&str], settings: Settings) -> (Engine, Vec<Arc<Fake>>) {
        let mut settings = settings;
        let ids: Vec<String> = emails
            .iter()
            .map(|_| mail::new_account_id().unwrap())
            .collect();
        settings.accounts = ids
            .iter()
            .zip(emails)
            .map(|(id, email)| imap_account(id, email))
            .collect();
        let engine = engine_over(settings);
        let fakes = ids.iter().zip(emails).map(|(id, email)| {
            let fake = Fake::new(email);
            let client: Arc<mail::Client> = fake.clone();
            let open = Open {
                client,
                store: Arc::new(Store::temp()),
                shown_again: Default::default(),
            };
            locked(&engine.open).insert(id.clone(), Arc::new(open));
            fake
        });
        let fakes = fakes.collect();
        (engine, fakes)
    }

    fn one_account() -> (Engine, Arc<Fake>, String) {
        let (engine, mut fakes) = engine_with(&["me@example.com"], Settings::default());
        let id = engine.listed_accounts()[0].id.clone();
        (engine, fakes.remove(0), id)
    }

    fn from(id: &str, address: &str, labels: &[&str], at: i64) -> Summary {
        let mut summary = Fake::thread(id, labels, at);
        summary.sender_address = address.into();
        summary.senders = vec![address.into()];
        summary
    }

    fn ids(groups: &[SenderGroup]) -> Vec<(&str, Vec<&str>)> {
        groups
            .iter()
            .map(|g| {
                let threads = g.threads.iter().map(|t| t.id.as_str()).collect();
                (g.sender.as_str(), threads)
            })
            .collect()
    }

    fn groups(engine: &Engine, account: Option<&String>, mailbox: Mailbox) -> Vec<SenderGroup> {
        engine
            .sender_groups(account.cloned(), mailbox, GroupOptions::default())
            .unwrap()
    }

    #[test]
    fn two_conversations_with_a_sender_are_a_group_and_one_is_not() {
        let (engine, fake, id) = one_account();
        fake.add(from("new", "Ana@example.org", INBOX, 30));
        fake.add(from("ben", "ben@example.org", INBOX, 20));
        fake.add(from("old", "ana@example.org", INBOX, 10));
        engine.refresh_mailbox(id.clone(), Mailbox::Inbox).unwrap();
        let found = groups(&engine, Some(&id), Mailbox::Inbox);
        assert_eq!(ids(&found), [("ana@example.org", vec!["new", "old"])]);
    }

    #[test]
    fn a_group_counts_more_than_a_page_of_kept_conversations() {
        let (engine, fake, id) = one_account();
        for n in 0..70 {
            fake.add(from(&format!("t{n}"), "ana@example.org", INBOX, 1000 - n));
        }
        let first = engine.refresh_mailbox(id.clone(), Mailbox::Inbox).unwrap();
        engine
            .load_more(id.clone(), Mailbox::Inbox, first.next_page.unwrap())
            .unwrap();
        let found = groups(&engine, Some(&id), Mailbox::Inbox);
        assert_eq!(found[0].threads.len(), 60);
    }

    #[test]
    fn a_sender_of_two_accounts_has_one_group_and_a_duplicate_counts_once() {
        let settings = Settings {
            deduplicate_mail: true,
            ..Settings::default()
        };
        let (engine, fakes) = engine_with(&["one@example.com", "two@example.com"], settings);
        let copy = |id: &str| {
            let mut summary = from(id, "ana@example.org", INBOX, 30);
            summary.authenticity = mail::Authenticity::Pass;
            summary.message_ids = vec!["<same@example.org>".into()];
            summary
        };
        fakes[0].add(copy("here"));
        fakes[1].add(copy("there"));
        fakes[1].add(from("other", "ana@example.org", INBOX, 10));
        for account in engine.listed_accounts() {
            engine.refresh_mailbox(account.id, Mailbox::Inbox).unwrap();
        }
        let found = groups(&engine, None, Mailbox::Inbox);
        assert_eq!(found.len(), 1);
        let threads = &found[0].threads;
        assert_eq!(threads.len(), 2, "the two copies are one row");
        assert_eq!(threads[0].copies.len(), 2);
        assert_eq!(threads[1].id, "other");
        assert!(threads.iter().all(|t| t.account_id.is_some()));
    }

    #[test]
    fn blocked_and_waiting_senders_are_not_grouped_in_an_inbox() {
        let (engine, fake, id) = one_account();
        for n in 0..2 {
            fake.add(from(&format!("b{n}"), "bad@example.org", INBOX, 10 + n));
            fake.add(from(&format!("a{n}"), "ana@example.org", INBOX, 20 + n));
        }
        engine.refresh_mailbox(id.clone(), Mailbox::Inbox).unwrap();
        engine
            .block_sender(id.clone(), "bad@example.org".into(), None, Mailbox::Inbox)
            .unwrap();
        let found = groups(&engine, Some(&id), Mailbox::Inbox);
        assert_eq!(ids(&found), [("ana@example.org", vec!["a1", "a0"])]);
    }

    #[test]
    fn an_alias_is_the_accounts_own() {
        let (engine, fakes) = engine_with(&["me@example.com"], Settings::default());
        locked(&engine.settings).accounts[0].aliases.push(Alias {
            address: "hello@work.example".into(),
            ..Alias::default()
        });
        let id = engine.listed_accounts()[0].id.clone();
        for n in 0..2 {
            let mut summary = from(&format!("t{n}"), "ana@example.org", INBOX, n);
            summary.people = vec![mail::Met {
                from: mail::Person {
                    name: String::new(),
                    address: "ana@example.org".into(),
                },
                to: vec![mail::Person {
                    name: String::new(),
                    address: "Hello@Work.example".into(),
                }],
                cc: Vec::new(),
                timestamp_ms: n,
                sent: false,
            }];
            fakes[0].add(summary);
        }
        engine.refresh_mailbox(id.clone(), Mailbox::Inbox).unwrap();
        assert_eq!(groups(&engine, Some(&id), Mailbox::Inbox).len(), 1);
    }

    #[test]
    fn sent_has_no_groups() {
        let (engine, fake, id) = one_account();
        for n in 0..2 {
            fake.add(from(&format!("s{n}"), "ana@example.org", &["SENT"], n));
        }
        engine.refresh_mailbox(id.clone(), Mailbox::Sent).unwrap();
        assert!(groups(&engine, Some(&id), Mailbox::Sent).is_empty());
    }

    #[test]
    fn options_leave_conversations_out_and_a_group_of_one_is_gone() {
        let (engine, fake, id) = one_account();
        let listed: [(&str, &str, &[&str]); 5] = [
            ("a1", "ana@example.org", &["INBOX", "UNREAD"]),
            ("a2", "ana@example.org", &["INBOX", "UNREAD", "STARRED"]),
            ("a3", "ana@example.org", INBOX),
            ("b1", "ben@example.org", &["INBOX", "UNREAD"]),
            ("b2", "ben@example.org", INBOX),
        ];
        for (at, (thread, address, labels)) in listed.iter().enumerate() {
            fake.add(from(thread, address, labels, 100 - at as i64));
        }
        engine.refresh_mailbox(id.clone(), Mailbox::Inbox).unwrap();
        let with = |unread_only, starred_apart| {
            let options = GroupOptions {
                unread_only,
                starred_apart,
            };
            engine
                .sender_groups(Some(id.clone()), Mailbox::Inbox, options)
                .unwrap()
        };
        assert_eq!(
            ids(&with(true, false)),
            [("ana@example.org", vec!["a1", "a2"])]
        );
        assert_eq!(
            ids(&with(false, true)),
            [
                ("ana@example.org", vec!["a1", "a3"]),
                ("ben@example.org", vec!["b1", "b2"])
            ]
        );
        assert!(with(true, true).is_empty());
    }

    #[test]
    fn with_conversations_off_the_apps_messages_are_grouped() {
        let settings = Settings {
            conversations: false,
            ..Settings::default()
        };
        let (engine, fakes) = engine_with(&["me@example.com"], settings);
        let id = engine.listed_accounts()[0].id.clone();
        for (thread, message, at) in [("t", "m1", 1), ("t", "m2", 2), ("u", "m3", 3)] {
            fakes[0].add_message(thread, message, INBOX, at);
        }
        engine.refresh_mailbox(id.clone(), Mailbox::Inbox).unwrap();
        assert!(groups(&engine, Some(&id), Mailbox::Inbox).is_empty());
        let mut rows = engine
            .messages_page(id.clone(), Mailbox::Inbox, None, 100)
            .unwrap()
            .threads;
        assert_eq!(rows.len(), 3);
        for row in &mut rows {
            row.sender_address = Some("ana@example.org".into());
            row.senders.clear();
        }
        let found =
            engine.sender_groups_of(Some(id), Mailbox::Inbox, GroupOptions::default(), rows);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].threads.len(), 3);
    }
}
