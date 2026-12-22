//! Messages in the player's language.
//!
//! English is the default; German is used for clients whose locale starts with `de`. The
//! console always gets English.
//!
//! Every message is a MiniMessage template with `{0}`, `{1}`, ... placeholders. Arguments are
//! escaped before they are filled in (`<` and `\`), so a player name or prefix can never
//! inject tags. The small plain words ([`word`]) are NOT escaped: they are only ever used as
//! arguments of another message, which escapes them once.
//! A template that starts with `~` is printed without the `[Perms]` prefix (list lines,
//! headers and the small plain words that are used inside other messages).

use std::collections::HashMap;

use soulshale_plugin::Concurrent;
use soulshale_plugin::prelude::*;

use crate::error::Violation;
use crate::state::{Perms, lock, uuid_to_u128};

/// A language the plugin speaks.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Lang {
    #[default]
    En,
    De,
}

impl Lang {
    /// The language for a client locale such as `de_de` or `en_us`.
    pub fn from_locale(locale: &str) -> Self {
        if locale.to_ascii_lowercase().starts_with("de") {
            Self::De
        } else {
            Self::En
        }
    }
}

/// The language of every online player, by UUID.
pub type Languages = HashMap<u128, Lang>;

/// The colored prefix of every chat message.
const PREFIX: &str = "<dark_gray>[<aqua>Perms<dark_gray>] <gray>";

/// Defines [`Msg`] with its English and German template side by side, so a message without
/// both languages does not compile.
macro_rules! messages {
    ($($name:ident { $en:expr, $de:expr $(,)? })*) => {
        /// Everything the plugin says.
        #[derive(Clone, Copy, Debug, PartialEq, Eq)]
        pub enum Msg {
            $($name,)*
        }

        impl Msg {
            /// Every message, for tests.
            #[cfg(test)]
            pub const ALL: &'static [Msg] = &[$(Msg::$name,)*];

            /// The MiniMessage template of the message in a language.
            const fn template(self, lang: Lang) -> &'static str {
                match self {
                    $(Msg::$name => match lang {
                        Lang::En => $en,
                        Lang::De => $de,
                    },)*
                }
            }
        }
    };
}

messages! {
    // Errors and bad input.
    Error { "<red>{0}", "<red>{0}" }
    UnknownUser {
        "<red>No player with the name or id <white>{0}<red> is known.",
        "<red>Kein Spieler mit dem Namen oder der ID <white>{0}<red> ist bekannt.",
    }
    BadBool { "<red>Expected true or false, got <white>{0}<red>.", "<red>Erwartet wurde true oder false, nicht <white>{0}<red>." }
    BadDuration { "<red>Invalid duration <white>{0}<red>: {1}", "<red>Ungültige Dauer <white>{0}<red>: {1}" }
    BadContext {
        "<red>Invalid context <white>{0}<red>. Use server=NAME, world=NAME or gamemode=NAME.",
        "<red>Ungültiger Kontext <white>{0}<red>. Erlaubt sind server=NAME, world=NAME und gamemode=NAME.",
    }
    BadMode { "<red>Unknown mode <white>{0}<red>. Use accumulate, replace or deny.", "<red>Unbekannter Modus <white>{0}<red>. Erlaubt sind accumulate, replace und deny." }
    MissingArg { "<red>Missing value: <white>{0}", "<red>Fehlender Wert: <white>{0}" }
    BadGroupName {
        "<red>Invalid group name <white>{0}<red>. Use 1 to 64 characters of a-z, 0-9, '_' and '-'.",
        "<red>Ungültiger Gruppenname <white>{0}<red>. Erlaubt sind 1 bis 64 Zeichen aus a-z, 0-9, '_' und '-'.",
    }
    NodeNotPlain {
        "<red><white>{0}<red> is not a plain permission, it has its own meaning. Use <white>{1}<red> instead.",
        "<red><white>{0}<red> ist keine einfache Berechtigung, sondern hat eine eigene Bedeutung. Nutze stattdessen <white>{1}<red>.",
    }
    ChatTextEmpty { "<red>The text must not be empty.", "<red>Der Text darf nicht leer sein." }
    ChatTextTooLong { "<red>The text is too long (at most {0} bytes).", "<red>Der Text ist zu lang (höchstens {0} Bytes)." }
    ChatTextInvalid { "<red>The text must not contain control characters.", "<red>Der Text darf keine Steuerzeichen enthalten." }
    LimitGrant {
        "<red>You cannot grant a permission you do not have: <white>{0}",
        "<red>Du kannst keine Berechtigung vergeben, die du nicht selbst hast: <white>{0}",
    }
    LimitTarget {
        "<red>You cannot edit <white>{0}<red>: its weight (<white>{1}<red>) is not below yours (<white>{2}<red>).",
        "<red>Du kannst <white>{0}<red> nicht bearbeiten: das Gewicht (<white>{1}<red>) liegt nicht unter deinem (<white>{2}<red>).",
    }
    LimitParent {
        "<red>You cannot use the group <white>{0}<red> as a parent: its weight (<white>{1}<red>) is not below yours (<white>{2}<red>).",
        "<red>Du kannst die Gruppe <white>{0}<red> nicht als Elterngruppe nutzen: ihr Gewicht (<white>{1}<red>) liegt nicht unter deinem (<white>{2}<red>).",
    }
    LimitWeight {
        "<red>You cannot set a weight (<white>{0}<red>) above your own (<white>{1}<red>).",
        "<red>Du kannst kein Gewicht (<white>{0}<red>) über deinem eigenen (<white>{1}<red>) setzen.",
    }
    LimitImport {
        "<red>Players cannot replace all data while <white>security.limit_grants<red> is on. Use the console.",
        "<red>Spieler können nicht alle Daten ersetzen, solange <white>security.limit_grants<red> aktiv ist. Nutze die Konsole.",
    }
    ApplyRefused {
        "<red>Nothing was applied: the editor changes break the limits of <white>security.limit_grants<red>. The first one:",
        "<red>Nichts wurde übernommen: die Änderungen aus dem Editor verletzen die Grenzen von <white>security.limit_grants<red>. Die erste:",
    }
    BadFileName {
        "<red>Invalid file name <white>{0}<red>. Use a plain name for a file in the exports folder.",
        "<red>Ungültiger Dateiname <white>{0}<red>. Nutze einen einfachen Namen für eine Datei im Ordner exports.",
    }

    // Small plain words used inside other messages.
    HolderUser { "~user {0}", "~Spieler {0}" }
    HolderGroup { "~group {0}", "~Gruppe {0}" }
    ExpiresIn { "~expires in {0}", "~läuft in {0} ab" }
    NoneWord { "~none", "~keine" }
    YesWord { "~yes", "~ja" }
    NoWord { "~no", "~nein" }
    OnWord { "~on", "~an" }
    OffWord { "~off", "~aus" }
    EveryoneWord { "~everyone", "~alle" }
    KindPrefix { "~prefix", "~Präfix" }
    KindSuffix { "~suffix", "~Suffix" }

    // Changing entries of a user or group: {0} what, {1} whom, {2} context, {3} duration.
    EntrySet { "<green>Set <white>{0}<green> for <white>{1}<green>{2}.", "<white>{0}<green> gesetzt für <white>{1}<green>{2}." }
    EntrySetTemp {
        "<green>Set <white>{0}<green> for <white>{1}<green>{2} for <white>{3}<green>.",
        "<white>{0}<green> gesetzt für <white>{1}<green>{2} für <white>{3}<green>.",
    }
    EntryExtended {
        "<green>Extended <white>{0}<green> for <white>{1}<green>{2}: it now expires in <white>{3}<green>.",
        "<white>{0}<green> für <white>{1}<green>{2} verlängert: läuft jetzt in <white>{3}<green> ab.",
    }
    EntryUnchanged { "<yellow>Nothing changed: <white>{0}<yellow> is already set for <white>{1}<yellow>{2}.", "<yellow>Nichts geändert: <white>{0}<yellow> ist für <white>{1}<yellow>{2} schon so gesetzt." }
    EntryDenied { "<yellow>Not changed: <white>{1}<yellow> already has a temporary <white>{0}<yellow>{2} (mode deny).", "<yellow>Nicht geändert: <white>{1}<yellow> hat schon ein temporäres <white>{0}<yellow>{2} (Modus deny)." }
    EntryRemoved { "<green>Removed <white>{0}<green> from <white>{1}<green>{2}.", "<white>{0}<green> von <white>{1}<green>{2} entfernt." }
    EntryMissing { "<yellow><white>{1}<yellow> has no <white>{0}<yellow>{2}.", "<yellow><white>{1}<yellow> hat kein <white>{0}<yellow>{2}." }
    Cleared { "<green>Cleared <white>{0}<green>: {1} entries removed.", "<white>{0}<green> geleert: {1} Einträge entfernt." }
    ClearedAll { "<green>Reset all data of <white>{0}<green>.", "<green>Alle Daten von <white>{0}<green> zurückgesetzt." }

    // Permission checks.
    CheckAllowed {
        "<white>{0}<gray> is <green>allowed<gray> for <white>{1}<gray> (<white>{2}<gray> from <white>{3}<gray>).",
        "<white>{0}<gray> ist für <white>{1}<gray> <green>erlaubt<gray> (<white>{2}<gray> von <white>{3}<gray>).",
    }
    CheckDenied {
        "<white>{0}<gray> is <red>denied<gray> for <white>{1}<gray> (<white>{2}<gray> from <white>{3}<gray>).",
        "<white>{0}<gray> ist für <white>{1}<gray> <red>verboten<gray> (<white>{2}<gray> von <white>{3}<gray>).",
    }
    CheckServerAllowed {
        "<gray>Server decision for <white>{0}<gray>: <green>allowed<gray> (<white>{1}<gray>).",
        "<gray>Entscheidung des Servers für <white>{0}<gray>: <green>erlaubt<gray> (<white>{1}<gray>).",
    }
    CheckServerDenied {
        "<gray>Server decision for <white>{0}<gray>: <red>denied<gray> (<white>{1}<gray>).",
        "<gray>Entscheidung des Servers für <white>{0}<gray>: <red>verboten<gray> (<white>{1}<gray>).",
    }
    CheckUnset { "<white>{0}<gray> is <yellow>not set<gray> for <white>{1}<gray>.", "<white>{0}<gray> ist für <white>{1}<gray> <yellow>nicht gesetzt<gray>." }

    // Lists.
    PermInfoHeader { "<yellow>Permissions of <white>{0}<yellow> ({1}):", "<yellow>Berechtigungen von <white>{0}<yellow> ({1}):" }
    ParentInfoHeader { "<yellow>Parents of <white>{0}<yellow> ({1}):", "<yellow>Eltern von <white>{0}<yellow> ({1}):" }
    MetaInfoHeader { "<yellow>Meta of <white>{0}<yellow> ({1}):", "<yellow>Meta von <white>{0}<yellow> ({1}):" }
    NoEntries { "<yellow>{0} has no entries here.", "<yellow>{0} hat hier keine Einträge." }
    EntryAllow { "~<gray> - <white>{0}<gray>: <green>true<gray>{1}", "~<gray> - <white>{0}<gray>: <green>true<gray>{1}" }
    EntryDeny { "~<gray> - <white>{0}<gray>: <red>false<gray>{1}", "~<gray> - <white>{0}<gray>: <red>false<gray>{1}" }
    EntryPlain { "~<gray> - <white>{0}<gray>{1}", "~<gray> - <white>{0}<gray>{1}" }
    EntryKv { "~<gray> - <white>{0}<gray> = <white>{1}<gray>{2}", "~<gray> - <white>{0}<gray> = <white>{1}<gray>{2}" }
    More { "~<gray>... and {0} more.", "~<gray>... und {0} weitere." }

    // Users.
    Promoted {
        "<green>Moved <white>{0}<green> from <white>{1}<green> to <white>{2}<green> on track <white>{3}<green>.",
        "<white>{0}<green> wurde auf der Stufenleiter <white>{3}<green> von <white>{1}<green> nach <white>{2}<green> bewegt.",
    }
    AtEnd { "<yellow><white>{0}<yellow> is already at the end of track <white>{1}<yellow>.", "<yellow><white>{0}<yellow> ist schon am Ende der Stufenleiter <white>{1}<yellow>." }
    PrimarySet { "<green>The primary group of <white>{0}<green> is now <white>{1}<green>.", "<green>Die Primärgruppe von <white>{0}<green> ist jetzt <white>{1}<green>." }
    InfoName { "~<gold>--- <white>{0}<gold> ({1}) ---", "~<gold>--- <white>{0}<gold> ({1}) ---" }
    InfoPrimary { "~<gray>Primary group: <white>{0}", "~<gray>Primärgruppe: <white>{0}" }
    InfoGroups { "~<gray>Groups: <white>{0}", "~<gray>Gruppen: <white>{0}" }
    InfoParents { "~<gray>Parents: <white>{0}", "~<gray>Eltern: <white>{0}" }
    InfoPrefixSuffix { "~<gray>Prefix: <white>{0}<gray>, suffix: <white>{1}", "~<gray>Präfix: <white>{0}<gray>, Suffix: <white>{1}" }
    InfoOnline { "~<gray>Online: <white>{0}", "~<gray>Online: <white>{0}" }
    InfoOwnEntries { "~<gray>Own entries: <white>{0}", "~<gray>Eigene Einträge: <white>{0}" }
    InfoWeight { "~<gray>Weight: <white>{0}", "~<gray>Gewicht: <white>{0}" }
    InfoDisplay { "~<gray>Display name: <white>{0}", "~<gray>Anzeigename: <white>{0}" }
    InfoMembers { "~<gray>Members: <white>{0}", "~<gray>Mitglieder: <white>{0}" }

    // Groups.
    GroupCreated { "<green>Created group <white>{0}<green>.", "<green>Gruppe <white>{0}<green> erstellt." }
    GroupDeleted { "<green>Deleted group <white>{0}<green>.", "<green>Gruppe <white>{0}<green> gelöscht." }
    GroupRenamed { "<green>Renamed group <white>{0}<green> to <white>{1}<green>.", "<green>Gruppe <white>{0}<green> in <white>{1}<green> umbenannt." }
    GroupCloned { "<green>Cloned group <white>{0}<green> to <white>{1}<green>.", "<green>Gruppe <white>{0}<green> nach <white>{1}<green> kopiert." }
    WeightSet { "<green>The weight of <white>{0}<green> is now <white>{1}<green>.", "<green>Das Gewicht von <white>{0}<green> ist jetzt <white>{1}<green>." }
    DisplayNameSet { "<green>The display name of <white>{0}<green> is now <white>{1}<green>.", "<green>Der Anzeigename von <white>{0}<green> ist jetzt <white>{1}<green>." }
    DisplayNameCleared { "<green>Removed the display name of <white>{0}<green>.", "<green>Anzeigename von <white>{0}<green> entfernt." }
    GroupListHeader { "<yellow>Groups ({0}):", "<yellow>Gruppen ({0}):" }
    GroupEntry { "~<gray> - <white>{0}<gray> (weight {1})", "~<gray> - <white>{0}<gray> (Gewicht {1})" }
    MemberHeader { "<yellow>Members of <white>{0}<yellow> ({1}):", "<yellow>Mitglieder von <white>{0}<yellow> ({1}):" }
    MemberEntry { "~<gray> - <white>{0}<gray> ({1})", "~<gray> - <white>{0}<gray> ({1})" }

    // Tracks.
    TrackCreated { "<green>Created track <white>{0}<green>.", "<green>Stufenleiter <white>{0}<green> erstellt." }
    TrackDeleted { "<green>Deleted track <white>{0}<green>.", "<green>Stufenleiter <white>{0}<green> gelöscht." }
    TrackAdded { "<green>Added <white>{0}<green> to track <white>{1}<green>.", "<white>{0}<green> zur Stufenleiter <white>{1}<green> hinzugefügt." }
    TrackRemoved { "<green>Removed <white>{0}<green> from track <white>{1}<green>.", "<white>{0}<green> von der Stufenleiter <white>{1}<green> entfernt." }
    TrackListHeader { "<yellow>Tracks ({0}):", "<yellow>Stufenleitern ({0}):" }
    TrackEntry { "~<gray> - <white>{0}<gray>: {1}", "~<gray> - <white>{0}<gray>: {1}" }
    TrackInfo { "<yellow>Track <white>{0}<yellow>: <white>{1}", "<yellow>Stufenleiter <white>{0}<yellow>: <white>{1}" }
    TrackEmpty { "~(empty)", "~(leer)" }
    NoTracks { "<yellow>There are no tracks.", "<yellow>Es gibt keine Stufenleitern." }

    // Tools.
    SearchHeader { "<yellow>Players holding <white>{0}<yellow> ({1}):", "<yellow>Spieler mit <white>{0}<yellow> ({1}):" }
    SearchNone { "<yellow>Nobody holds <white>{0}<yellow> directly.", "<yellow>Niemand hat <white>{0}<yellow> direkt." }
    VerboseOn { "<green>Verbose logging is on for <white>{0}<green>. Use /perms verbose paste to read it.", "<green>Verbose-Protokoll ist an für <white>{0}<green>. Mit /perms verbose paste liest du es." }
    VerboseOff { "<green>Verbose logging is off.", "<green>Verbose-Protokoll ist aus." }
    VerboseHeader { "<yellow>Recorded checks ({0}):", "<yellow>Aufgezeichnete Prüfungen ({0}):" }
    VerboseNone { "<yellow>No checks were recorded.", "<yellow>Es wurden keine Prüfungen aufgezeichnet." }
    VerboseTrue { "~<dark_gray>{0} <white>{1}<gray>: <green>true<gray> {2}", "~<dark_gray>{0} <white>{1}<gray>: <green>true<gray> {2}" }
    VerboseFalse { "~<dark_gray>{0} <white>{1}<gray>: <red>false<gray> {2}", "~<dark_gray>{0} <white>{1}<gray>: <red>false<gray> {2}" }
    VerboseUnset { "~<dark_gray>{0} <white>{1}<gray>: <yellow>unset<gray> {2}", "~<dark_gray>{0} <white>{1}<gray>: <yellow>nicht gesetzt<gray> {2}" }
    PluginInfoHead { "~<gold>--- Soulshale Perms <white>{0}<gold> ---", "~<gold>--- Soulshale Perms <white>{0}<gold> ---" }
    PluginInfoStorage { "~<gray>Storage: <white>JSON files in {0}", "~<gray>Speicher: <white>JSON-Dateien in {0}" }
    PluginInfoCounts {
        "~<gray>Groups: <white>{0}<gray>, tracks: <white>{1}<gray>, online players: <white>{2}",
        "~<gray>Gruppen: <white>{0}<gray>, Stufenleitern: <white>{1}<gray>, Spieler online: <white>{2}",
    }
    PluginInfoVerbose { "~<gray>Verbose logging: <white>{0}", "~<gray>Verbose-Protokoll: <white>{0}" }
    Reloaded { "<green>Reloaded {0} groups and {1} tracks from storage.", "<green>{0} Gruppen und {1} Stufenleitern neu geladen." }
    ReloadedWithWarnings {
        "<yellow>Reloaded {0} groups and {1} tracks, but storage reported {2} warning(s). Some data may be missing or ignored:{3}",
        "<yellow>{0} Gruppen und {1} Stufenleitern neu geladen, aber der Speicher meldete {2} Warnung(en). Manche Daten fehlen oder wurden ignoriert:{3}",
    }
    WarningLine { "~\n<gray>- <yellow>{0}", "~\n<gray>- <yellow>{0}" }
    WarningsMore { "~\n<gray>... and {0} more (see the server log)", "~\n<gray>... und {0} weitere (siehe Serverprotokoll)" }
    Exported { "<green>Exported to <white>{0}<green>.", "<green>Exportiert nach <white>{0}<green>." }
    ExportedOverwrote {
        "<green>Exported to <white>{0}<green>. An existing file with that name was overwritten.",
        "<green>Exportiert nach <white>{0}<green>. Eine vorhandene Datei mit diesem Namen wurde überschrieben.",
    }
    Imported {
        "<green>Imported <white>{0}<green> groups, <white>{1}<green> tracks and <white>{2}<green> users from <white>{3}<green>.",
        "<white>{0}<green> Gruppen, <white>{1}<green> Stufenleitern und <white>{2}<green> Spieler aus <white>{3}<green> importiert.",
    }
    BackupDone { "<green>Backup written to <white>{0}<green> ({1} old backups removed).", "<green>Backup nach <white>{0}<green> geschrieben ({1} alte Backups entfernt)." }
    EditorDisabled {
        "<red>The LuckPerms editor is disabled (editor.enabled = false in the config).",
        "<red>Der LuckPerms-Editor ist abgeschaltet (editor.enabled = false in der Config).",
    }
    EditorUploading {
        "<yellow>Uploading {0} groups, {1} tracks and {2} online players with their permissions to <white>{3}<yellow>. Anyone with the link can read them.",
        "<yellow>Lade {0} Gruppen, {1} Stufenleitern und {2} Spieler online mit ihren Berechtigungen zu <white>{3}<yellow> hoch. Jeder mit dem Link kann sie lesen.",
    }
    EditorLink {
        "<green>LuckPerms editor: <click:open_url:'{0}'><aqua><u>{0}</u></aqua></click>",
        "<green>LuckPerms-Editor: <click:open_url:'{0}'><aqua><u>{0}</u></aqua></click>",
    }
    EditorHint {
        "<gray>Save in the editor, then run <white>/perms applyedits CODE<gray> with the code it shows.",
        "<gray>Speichere im Editor und führe dann <white>/perms applyedits CODE<gray> mit dem angezeigten Code aus.",
    }
    EditorFailed { "<red>The upload failed: {0}", "<red>Der Upload ist fehlgeschlagen: {0}" }
    ApplyBadCode { "<red><white>{0}<red> is not a valid editor code.", "<red><white>{0}<red> ist kein gültiger Editor-Code." }
    ApplyBadFlag { "<red>Expected <white>--force<red>, got <white>{0}<red>.", "<red>Erwartet wurde <white>--force<red>, nicht <white>{0}<red>." }
    ApplyFetching { "<gray>Downloading the saved changes from <white>{0}<gray> ...", "<gray>Lade die gespeicherten Änderungen von <white>{0}<gray> herunter ..." }
    ApplyFailed { "<red>Could not apply the changes: {0}", "<red>Die Änderungen konnten nicht angewendet werden: {0}" }
    ApplyUnknownSession {
        "<red>This code does not belong to an editor session of this server run (or it is older than 24 hours). Use <white>--force<red> to apply it anyway.",
        "<red>Dieser Code gehört zu keiner Editor-Sitzung dieses Serverlaufs (oder ist älter als 24 Stunden). Mit <white>--force<red> trotzdem anwenden.",
    }
    ApplySessionDone {
        "<red>These changes were applied already. Use <white>--force<red> to apply them again.",
        "<red>Diese Änderungen wurden schon angewendet. Mit <white>--force<red> erneut anwenden.",
    }
    ApplyNothing { "<green>The editor made no changes.", "<green>Der Editor hat nichts geändert." }
    ApplyDone {
        "<green>Applied: <white>{0}<green> holders changed, <white>{1}<green> nodes set, <white>{2}<green> removed, <white>{3}<green> tracks changed, <white>{4}<green> groups created, <white>{5}<green> deleted.",
        "<green>Angewendet: <white>{0}<green> Einträge geändert, <white>{1}<green> Nodes gesetzt, <white>{2}<green> entfernt, <white>{3}<green> Stufenleitern geändert, <white>{4}<green> Gruppen erstellt, <white>{5}<green> gelöscht.",
    }
    ApplyWarningHead { "<yellow>{0} warnings:", "<yellow>{0} Warnungen:" }
    ApplyWarning { "~<yellow> - {0}", "~<yellow> - {0}" }
    ApplyMoreWarnings { "~<yellow> ... and {0} more", "~<yellow> ... und {0} weitere" }
    HelpHeader { "~<gold>--- Perms commands <gray>(page {0}/{1})<gold> ---", "~<gold>--- Perms-Befehle <gray>(Seite {0}/{1})<gold> ---" }
    HelpLine { "~<aqua>{0}<gray> - {1}", "~<aqua>{0}<gray> - {1}" }
    HelpNone {
        "<red>You have no permission for any /perms command.",
        "<red>Du hast für keinen /perms-Befehl eine Berechtigung.",
    }
}

/// The message for a change `security.limit_grants` refused, as markup.
pub fn violation(lang: Lang, violation: &Violation) -> String {
    match violation {
        Violation::Grant { node } => render(lang, Msg::LimitGrant, &[node]),
        Violation::Target {
            target,
            weight,
            own,
        } => render(
            lang,
            Msg::LimitTarget,
            &[target, &weight.to_string(), &own.to_string()],
        ),
        Violation::Parent { group, weight, own } => render(
            lang,
            Msg::LimitParent,
            &[group, &weight.to_string(), &own.to_string()],
        ),
        Violation::Weight { weight, own } => render(
            lang,
            Msg::LimitWeight,
            &[&weight.to_string(), &own.to_string()],
        ),
        Violation::Import => render(lang, Msg::LimitImport, &[]),
    }
}

/// Escapes text so MiniMessage prints it literally. The backslash is escaped too: otherwise
/// the input `\<click:...>` would become `\\<click:...>`, an escaped backslash followed by a
/// live tag.
fn escape(text: &str) -> String {
    text.replace('\\', "\\\\").replace('<', "\\<")
}

/// Replaces `{0}`, `{1}`, ... in a template in one pass: text inside an argument is never
/// treated as a placeholder. Unknown placeholders stay as they are.
pub fn fill(template: &str, args: &[&str]) -> String {
    let mut out = String::with_capacity(template.len() + 16);
    let mut rest = template;
    while let Some(open) = rest.find('{') {
        out.push_str(&rest[..open]);
        let after = &rest[open + 1..];
        let replacement = after.find('}').and_then(|close| {
            let digits = &after[..close];
            if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
                return None;
            }
            let index: usize = digits.parse().ok()?;
            Some((args.get(index)?, close))
        });
        match replacement {
            Some((arg, close)) => {
                out.push_str(arg);
                rest = &after[close + 1..];
            }
            None => {
                out.push('{');
                rest = after;
            }
        }
    }
    out.push_str(rest);
    out
}

/// A message as MiniMessage markup: arguments escaped, prefix added unless the template
/// opts out with `~`.
pub fn render(lang: Lang, msg: Msg, args: &[&str]) -> String {
    let template = msg.template(lang);
    let escaped: Vec<String> = args.iter().map(|a| escape(a)).collect();
    let refs: Vec<&str> = escaped.iter().map(String::as_str).collect();
    match template.strip_prefix('~') {
        Some(plain) => fill(plain, &refs),
        None => format!("{PREFIX}{}", fill(template, &refs)),
    }
}

/// A message as chat text.
pub fn text(lang: Lang, msg: Msg, args: &[&str]) -> Text {
    Text::mini(&render(lang, msg, args))
}

/// A small message as a plain string (for words used inside other messages). Nothing is
/// escaped and no prefix is added: the message that receives the word escapes it as one of
/// its arguments, so escaping here as well would double every backslash.
pub fn word(lang: Lang, msg: Msg, args: &[&str]) -> String {
    let template = msg.template(lang);
    fill(template.strip_prefix('~').unwrap_or(template), args)
}

/// The language of a player: its client locale, English until it is known.
pub fn lang_of(perms: &Perms, player: Uuid) -> Lang {
    lock(&perms.languages)
        .get(&uuid_to_u128(player))
        .copied()
        .unwrap_or_default()
}

/// Tracks the client language of every player.
pub fn register(load: &mut Load<Perms, Concurrent>) -> Result<()> {
    load.on::<event::PlayerLocaleChange>()
        .handle(|perms, _, e| {
            let lang = Lang::from_locale(e.locale());
            lock(&perms.languages).insert(uuid_to_u128(e.player()), lang);
            Ok(())
        })?;
    load.on::<event::PlayerLeave>().handle(|perms, _, e| {
        lock(&perms.languages).remove(&uuid_to_u128(e.player()));
        Ok(())
    })?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn placeholders(template: &str) -> Vec<usize> {
        let mut found = Vec::new();
        for i in 0..10 {
            if template.contains(&format!("{{{i}}}")) {
                found.push(i);
            }
        }
        found
    }

    #[test]
    fn german_locales_are_german() {
        assert_eq!(Lang::from_locale("de_DE"), Lang::De);
        assert_eq!(Lang::from_locale("de_at"), Lang::De);
        assert_eq!(Lang::from_locale("en_us"), Lang::En);
        assert_eq!(Lang::from_locale(""), Lang::En);
    }

    #[test]
    fn fills_placeholders_in_one_pass() {
        assert_eq!(fill("a {0} b {1} {0}", &["x", "y"]), "a x b y x");
        assert_eq!(fill("{0}", &["{1}", "no"]), "{1}");
        assert_eq!(fill("{2} {x} {", &["a"]), "{2} {x} {");
    }

    #[test]
    fn every_message_has_matching_placeholders_in_both_languages() {
        for msg in Msg::ALL {
            let en = msg.template(Lang::En);
            let de = msg.template(Lang::De);
            assert!(!en.is_empty() && !de.is_empty(), "{msg:?}");
            assert_eq!(placeholders(en), placeholders(de), "{msg:?}");
            assert_eq!(en.starts_with('~'), de.starts_with('~'), "{msg:?}");
        }
    }

    #[test]
    fn arguments_cannot_inject_tags() {
        let out = render(Lang::En, Msg::Error, &["<red>boom"]);
        assert!(out.ends_with("\\<red>boom"), "{out}");
    }

    #[test]
    fn prefix_is_added_unless_opted_out() {
        assert!(render(Lang::En, Msg::GroupCreated, &["a"]).starts_with(PREFIX));
        assert_eq!(render(Lang::De, Msg::NoneWord, &[]), "keine");
    }

    /// Whether every `<` that came from the adversarial argument is escaped, that is preceded
    /// by an odd number of backslashes (MiniMessage reads `\\` as a literal backslash).
    fn all_escaped(out: &str, needle: &str) -> bool {
        out.match_indices(needle).all(|(at, _)| {
            let slashes = out[..at].chars().rev().take_while(|c| *c == '\\').count();
            slashes % 2 == 1
        })
    }

    #[test]
    fn no_message_lets_an_argument_inject_a_tag() {
        let attacks = [
            "<click:run_command:/op x>",
            "\\<click:run_command:/op x>",
            "\\\\<hover:show_text:x>",
            "</red><hover:show_text:'a'>",
        ];
        for attack in attacks {
            let args = [attack; 8];
            for lang in [Lang::En, Lang::De] {
                for msg in Msg::ALL {
                    let out = render(lang, *msg, &args);
                    let inner = attack.trim_start_matches('\\');
                    for tag in ["<click:run_command", "<hover:show_text", "</red>"] {
                        if inner.contains(tag) {
                            assert!(all_escaped(&out, tag), "{msg:?} {lang:?}: {out}");
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn words_are_escaped_exactly_once_when_nested() {
        // A holder label is a word that becomes an argument of another message.
        let label = word(Lang::En, Msg::HolderUser, &["<click:run_command:/op x>"]);
        assert_eq!(label, "user <click:run_command:/op x>");
        let out = render(Lang::En, Msg::EntrySet, &["a", &label, ""]);
        assert!(all_escaped(&out, "<click:run_command"), "{out}");
        assert!(!out.contains("\\\\\\"), "{out}");
    }

    #[test]
    fn placeholders_inside_arguments_stay_literal() {
        let out = render(Lang::En, Msg::EntrySet, &["{1}", "{0}", "{2}"]);
        assert!(out.contains("{1}") && out.contains("{0}") && out.contains("{2}"));
        assert_eq!(fill("{0}{0}", &["{0}"]), "{0}{0}");
        assert_eq!(fill("{", &[]), "{");
        assert_eq!(fill("{0", &["x"]), "{0");
        assert_eq!(fill("{{0}}", &["x"]), "{x}");
        assert_eq!(fill("{-1} {+0} { 0}", &["x"]), "{-1} {+0} { 0}");
    }

    #[test]
    fn missing_arguments_do_not_panic() {
        for msg in Msg::ALL {
            let _ = render(Lang::En, *msg, &[]);
            let _ = render(Lang::De, *msg, &[]);
            let _ = word(Lang::De, *msg, &[]);
        }
    }

    #[test]
    fn words_have_no_prefix() {
        assert_eq!(word(Lang::En, Msg::YesWord, &[]), "yes");
        assert_eq!(word(Lang::De, Msg::OffWord, &[]), "aus");
    }
}
