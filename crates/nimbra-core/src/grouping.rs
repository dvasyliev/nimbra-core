//! Which conversations share a row where mail is grouped by sender: those with one person
//! or service.

use std::collections::HashMap;

use crate::blocking::Screen;
use crate::listing::{Row, inbox_like};
use crate::mail::{self, View};
use crate::mailstore::MailStore;
use crate::store::Store;

/// How many conversations of a mailbox are looked through for its groups, and at a time.
const LOOK_THROUGH: usize = 20_000;
const LOOK_PAGE: usize = 500;

/// Which conversations a group counts.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct GroupOptions {
    /// Only the unread ones (the Unread filter).
    pub unread_only: bool,
    /// Not the starred ones, which keep rows of their own (Starred first).
    pub starred_apart: bool,
}

impl GroupOptions {
    /// Whether a conversation that is `unread` or `starred` can share a row.
    pub fn takes(&self, unread: bool, starred: bool) -> bool {
        (unread || !self.unread_only) && !(starred && self.starred_apart)
    }
}

/// Whom a conversation is with, in lower case, when that is one person or service
/// (`entry_among`).
pub fn entry_of(row: &Row, own: &[String]) -> Option<String> {
    let header = &row.header;
    let written_to = header.to.iter().chain(&header.cc);
    entry_among(
        std::iter::once(row.sender_address.as_str())
            .chain(row.cast.senders.iter().map(|p| p.address.as_str())),
        written_to
            .chain(&row.cast.recipients)
            .map(|p| p.address.as_str()),
        own,
    )
}

/// The one address among those who `wrote` and those `written_to`, the account's `own`
/// aside, in lower case. None with several, which keeps a row of its own, and for mail to
/// oneself. An address nobody reads (`noreply@…`) among those written to is no one.
pub fn entry_among<'a>(
    wrote: impl IntoIterator<Item = &'a str>,
    written_to: impl IntoIterator<Item = &'a str>,
    own: &[String],
) -> Option<String> {
    let answered = written_to
        .into_iter()
        .filter(|address| !unanswerable(address.trim()));
    let mut one: Option<&str> = None;
    for address in wrote.into_iter().chain(answered) {
        let address = address.trim();
        if address.is_empty() || own.iter().any(|own| own.eq_ignore_ascii_case(address)) {
            continue;
        }
        if one.is_some_and(|one| !one.eq_ignore_ascii_case(address)) {
            return None;
        }
        one = Some(address);
    }
    one.filter(|address| mail::is_address(address))
        .map(str::to_lowercase)
}

/// Whether `view`'s senders are grouped: an inbox, a label or folder, All Mail, Done, Trash
/// and Spam, of one account or of every account.
pub fn groups_senders(view: View) -> bool {
    let rest = [View::AllMail, View::Done, View::Trash, View::Spam];
    inbox_like(view) || matches!(view.base(), View::Label(_)) || rest.contains(&view.base())
}

/// The conversations kept in a mailbox that can share a row, newest first, each with whom it
/// is with (`entry_of`): at most 20,000 are looked through. With `messages`, the messages
/// listed one by one. `records`: the account's record store, for an inbox to leave out its
/// blocked and waiting mail. Blocking (disk), never the network.
pub fn sender_rows(
    db: &MailStore,
    records: Option<&Store>,
    view: View,
    label_id: Option<&str>,
    own: &[String],
    messages: bool,
    options: GroupOptions,
) -> anyhow::Result<Vec<(String, Row)>> {
    let mut found = Vec::new();
    if !groups_senders(view) {
        return Ok(found);
    }
    let screen = records.map(Screen::load);
    let mut cursor: Option<String> = None;
    for _ in 0..LOOK_THROUGH / LOOK_PAGE {
        let mut page = db.page_of(
            view.base(),
            label_id,
            cursor.as_deref(),
            LOOK_PAGE,
            messages,
        )?;
        if let Some(screen) = &screen {
            screen.drop_rows(view, &mut page.rows);
        }
        found.extend(
            page.rows
                .into_iter()
                .filter(|row| options.takes(row.unread, row.starred))
                .filter_map(|row| Some((entry_of(&row, own)?, row))),
        );
        cursor = page.cursor;
        if page.at_edge || cursor.is_none() {
            break;
        }
    }
    Ok(found)
}

/// The groups among `entries` (whom with, and what): those of two or more, each in the order
/// given, the groups in the order of their first.
pub fn groups<T>(entries: impl IntoIterator<Item = (String, T)>) -> Vec<(String, Vec<T>)> {
    let mut groups: Vec<(String, Vec<T>)> = Vec::new();
    let mut at: HashMap<String, usize> = HashMap::new();
    for (entry, one) in entries {
        let at = *at.entry(entry.clone()).or_insert_with(|| {
            groups.push((entry, Vec::new()));
            groups.len() - 1
        });
        groups[at].1.push(one);
    }
    groups.retain(|(_, of)| of.len() >= 2);
    groups
}

/// Whether `address` is one nobody reads (`repo@noreply.github.com`): among a mail's
/// recipients it is no one else in the conversation.
fn unanswerable(address: &str) -> bool {
    address.rsplit_once('@').is_some_and(|(name, domain)| {
        let none = |part: &str| {
            part.eq_ignore_ascii_case("noreply") || part.eq_ignore_ascii_case("no-reply")
        };
        none(name) || domain.split('.').next().is_some_and(none)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::Fake;
    use std::sync::Arc;

    const ME: &str = "me@example.com";
    const ALIAS: &str = "hello@work.example";

    fn own() -> Vec<String> {
        vec![ME.into(), ALIAS.into()]
    }

    fn person(address: &str) -> mail::Person {
        mail::Person {
            name: String::new(),
            address: address.into(),
        }
    }

    /// A row from `sender`, written to `recipients`.
    fn row(sender: &str, recipients: &[&str]) -> Row {
        let mut summary = Fake::thread("t", &["INBOX"], 1);
        summary.sender_address = sender.into();
        let mut row = Row::from_summary(summary);
        row.cast.senders = vec![person(sender)];
        row.cast.recipients = recipients.iter().map(|a| person(a)).collect();
        row
    }

    #[test]
    fn a_conversation_with_one_address_is_with_it_in_any_case() {
        let entry = entry_of(&row("Ana@Example.org", &[ME, "ana@example.org"]), &own());
        assert_eq!(entry.as_deref(), Some("ana@example.org"));
        // Mail to them alone.
        let entry = entry_of(&row("ME@example.com", &["ana@example.org"]), &own());
        assert_eq!(entry.as_deref(), Some("ana@example.org"));
    }

    #[test]
    fn a_conversation_with_two_people_is_with_no_one() {
        let two = row("ana@example.org", &[ME, "ben@example.org"]);
        assert_eq!(entry_of(&two, &own()), None);
        let mut copied = row("ana@example.org", &[ME]);
        copied.header.cc = vec![person("ben@example.org")];
        assert_eq!(entry_of(&copied, &own()), None);
    }

    #[test]
    fn an_address_nobody_reads_among_the_recipients_is_no_one() {
        for nobody in [
            "noreply@github.com",
            "No-Reply@shop.example",
            "repo@noreply.github.com",
        ] {
            let entry = entry_of(&row("ana@example.org", &[ME, nobody]), &own());
            assert_eq!(entry.as_deref(), Some("ana@example.org"), "{nobody}");
        }
        // As the sender it is the service itself.
        let entry = entry_of(&row("noreply@github.com", &[ME]), &own());
        assert_eq!(entry.as_deref(), Some("noreply@github.com"));
    }

    #[test]
    fn mail_to_oneself_is_with_no_one_and_an_alias_is_oneself() {
        assert_eq!(entry_of(&row(ME, &[ME]), &own()), None);
        assert_eq!(entry_of(&row(ME, &[ALIAS]), &own()), None);
        let entry = entry_of(&row("ana@example.org", &["Hello@Work.example"]), &own());
        assert_eq!(entry.as_deref(), Some("ana@example.org"));
    }

    #[test]
    fn which_mailboxes_are_grouped() {
        for view in [
            View::Inbox,
            View::ALL_INBOXES,
            View::Primary,
            View::Other,
            View::Label(0),
            View::AllMail,
            View::Done,
            View::Trash,
            View::Spam,
            View::every(View::Done),
        ] {
            assert!(groups_senders(view), "{view:?}");
        }
        for view in [
            View::Search,
            View::Sent,
            View::Drafts,
            View::Snoozed,
            View::Reminders,
            View::Starred,
            View::Scheduled,
            View::every(View::Sent),
        ] {
            assert!(!groups_senders(view), "{view:?}");
        }
    }

    #[test]
    fn a_group_is_two_or_more() {
        let entries = [("b", 1), ("a", 2), ("c", 3), ("a", 4), ("b", 5)];
        let found = groups(entries.map(|(entry, n)| (entry.to_string(), n)));
        assert_eq!(
            found,
            [("b".to_string(), vec![1, 5]), ("a".to_string(), vec![2, 4])]
        );
    }

    /// The inbox of `count` conversations from Ana, the odd ones unread and every third
    /// starred, listed into a store.
    fn listed(count: i64) -> Arc<MailStore> {
        let fake = Fake::new(ME);
        for n in 0..count {
            let mut labels = vec!["INBOX"];
            if n % 2 == 1 {
                labels.push("UNREAD");
            }
            if n % 3 == 0 {
                labels.push("STARRED");
            }
            let mut summary = Fake::thread(&format!("t{n}"), &labels, 1_000_000 - n);
            summary.sender_address = "ana@example.org".into();
            fake.add(summary);
        }
        let db = MailStore::temp();
        db.set_window(crate::mailstore::Window::Everything).unwrap();
        let client: Arc<mail::Client> = fake;
        let mut cursor = None;
        loop {
            let page =
                crate::mailstore::page(&*client, &db, View::Inbox, None, cursor.as_deref(), 500)
                    .unwrap();
            cursor = page.cursor;
            if cursor.is_none() {
                return db;
            }
        }
    }

    fn ids(db: &MailStore, options: GroupOptions) -> Vec<String> {
        let found = sender_rows(db, None, View::Inbox, None, &own(), false, options).unwrap();
        found.into_iter().filter_map(|(_, row)| row.id).collect()
    }

    #[test]
    fn the_kept_mail_is_looked_through_page_after_page() {
        let db = listed(1_201);
        let found = ids(&db, GroupOptions::default());
        assert_eq!(found.len(), 1_201);
        assert_eq!((found[0].as_str(), found[1_200].as_str()), ("t0", "t1200"));
    }

    #[test]
    fn the_options_leave_conversations_out() {
        let db = listed(6);
        let unread = GroupOptions {
            unread_only: true,
            ..Default::default()
        };
        assert_eq!(ids(&db, unread), ["t1", "t3", "t5"]);
        let apart = GroupOptions {
            starred_apart: true,
            ..Default::default()
        };
        assert_eq!(ids(&db, apart), ["t1", "t2", "t4", "t5"]);
    }

    #[test]
    fn a_mailbox_that_is_not_grouped_gives_nothing() {
        let db = listed(2);
        let found = sender_rows(
            &db,
            None,
            View::Sent,
            None,
            &own(),
            false,
            GroupOptions::default(),
        );
        assert!(found.unwrap().is_empty());
    }
}
