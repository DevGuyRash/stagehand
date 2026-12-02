//! An explicit roster is ordered by client number. The server still owns its separate admin account.
use anyhow::{Result, bail};
use serde::Deserialize;
use std::collections::HashSet;

#[derive(Debug, Clone, Default, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Roster {
    #[serde(default)]
    pub clients: Vec<Client>,
}

#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Client {
    pub username: Option<String>,
    #[serde(default = "ordinary")]
    pub role: String,
}

fn ordinary() -> String {
    "user".into()
}

impl Client {
    pub fn username(&self, index: usize) -> String {
        self.username.clone().unwrap_or_else(|| format!("labplayer{index}"))
    }
}

impl Roster {
    /// Check every account by the game's own rules, then that the roster names as many clients as the session has.
    pub fn validate(&self, count: u32) -> Result<()> {
        let mut names = HashSet::new();
        for (index, client) in self.clients.iter().enumerate() {
            let name = client.username(index);
            // GameClient.doConnect trims the account. A line break also breaks the fixture connection file, and the
            // server's console commands take the name as Java's (.+), whose dot stops at any line terminator.
            // ServerWorldDatabase.isValidUserName uses Java String.length and also calls the live WordsFilter.
            if name.trim_matches(|c| c <= ' ') != name
                || !(2..=32).contains(&name.encode_utf16().count())
                || name.contains([
                    ';', '@', '$', ',', '\\', '/', '.', '\'', '?', '"', '\0', '\r', '\n', '\u{85}', '\u{2028}',
                    '\u{2029}',
                ])
                || (name.to_ascii_lowercase().starts_with("admin") && name != "admin")
            {
                bail!("invalid account username for client{index}: {name:?}");
            }
            if !names.insert(name.to_ascii_lowercase()) {
                bail!("duplicate account username for client{index}: {name:?}");
            }
            // SetAccessLevelCommand takes a Java regex word. The running server decides which roles can log in.
            if client.role.is_empty() || !client.role.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_') {
                bail!("invalid role for client{index}: {:?}", client.role);
            }
        }
        if !self.clients.is_empty() && self.clients.len() != count as usize {
            bail!("the roster names {} clients but the session requests {count}", self.clients.len());
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::{Client, Roster};

    fn one(username: &str, role: &str) -> Roster {
        Roster { clients: vec![Client { username: Some(username.into()), role: role.into() }] }
    }

    #[test]
    fn accounts_follow_the_game_s_own_rules_for_names() {
        // ServerWorldDatabase.isValidUserName: 2 to 32 UTF-16 units, none of ;@$,\/.'?" and no name starting with
        // "admin" but "admin" itself. A space inside is the game's; a space at either end would be trimmed away.
        for good in ["Lab Friend One", "ab", &"x".repeat(32), "admin", "Ünïcødé"] {
            assert!(one(good, "user").validate(1).is_ok(), "{good:?}");
        }
        for bad in [
            "a",
            &"x".repeat(33),
            " lead",
            "trail ",
            "Admin2",
            "adminx",
            "a.b",
            "a/b",
            "a\"b",
            "a\nb",
            "Lab\u{2028}Friend",
            "a\u{85}b",
        ] {
            assert!(one(bad, "user").validate(1).is_err(), "{bad:?}");
        }
        assert!(one("Bob", "Mod-erator").validate(1).is_err());
        assert!(one("Bob", "").validate(1).is_err());
        // Two accounts the game would take for one, and a roster of the wrong length, are refused too.
        let twins = Roster {
            clients: vec![
                Client { username: Some("Bob".into()), role: "user".into() },
                Client { username: Some("bob".into()), role: "user".into() },
            ],
        };
        assert!(twins.validate(2).is_err());
        assert!(one("Bob", "user").validate(2).is_err());
        // Unnamed clients are labplayerN.
        let unnamed = Roster { clients: vec![Client { username: None, role: "user".into() }] };
        assert_eq!(unnamed.clients[0].username(0), "labplayer0");
    }
}
