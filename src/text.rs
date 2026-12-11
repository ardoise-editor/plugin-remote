//! The texts of the plugin, in English and French.

use std::sync::atomic::{AtomicBool, Ordering};

static FRENCH: AtomicBool = AtomicBool::new(false);

/// The language of the editor.
pub fn set_locale(locale: &str) {
    FRENCH.store(locale.starts_with("fr"), Ordering::Relaxed);
}

pub fn french() -> bool {
    FRENCH.load(Ordering::Relaxed)
}

/// The text of a key, in the language of the editor.
pub fn t(key: &str) -> &'static str {
    let found = TEXTS.iter().find(|(k, ..)| *k == key);
    debug_assert!(found.is_some(), "no text for {key}");
    let (_, en, fr) = found.copied().unwrap_or_default();
    if french() {
        fr
    } else {
        en
    }
}

/// The key, the English, the French.
const TEXTS: &[(&str, &str, &str)] = &[
    ("folder", "Folder", "Dossier"),
    ("recent", "Recent", "Récentes"),
    ("bad_host", "Give the machine as user@host (or a name of ~/.ssh/config)", "Donnez la machine sous la forme utilisateur@machine (ou un nom de ~/.ssh/config)"),
    ("sending", "Sending to", "Envoi à"),
    ("sent", "Sent to", "Envoyé à"),
    ("send_failed", "Not sent to the server (the local copy is saved)", "Pas envoyé au serveur (la copie locale est enregistrée)"),
    ("not_saved", "The settings could not be saved", "Les réglages n'ont pas pu être enregistrés"),
    ("empty", "This folder is empty", "Ce dossier est vide"),
    ("is_folder", "This is a folder", "C'est un dossier"),
    ("not_a_file", "This is not a file that can be opened", "Ce n'est pas un fichier que l'on peut ouvrir"),
    ("missing", "There is no such file on the server", "Ce fichier n'existe pas sur le serveur"),
    ("too_large", "The file is larger than the size allowed in the settings of the plugin", "Le fichier dépasse la taille permise dans les réglages du plugin"),
    ("changed", "The file changed on the server since it was opened", "Le fichier a changé sur le serveur depuis son ouverture"),
    ("cut", "The connection was cut: the file on the server was left as it was", "La connexion a été coupée : le fichier du serveur est resté tel quel"),
    ("partial", "The server could not write the whole file (is its disk full?): make room and save again", "Le serveur n'a pas pu écrire tout le fichier (disque plein ?) : faites de la place et enregistrez à nouveau"),
    ("timeout", "The server stopped answering", "Le serveur ne répond plus"),
    ("conflict", "The file is not the same here and on the server", "Le fichier n'est pas le même ici et sur le serveur"),
    ("conflict_text", "The version here has changes that the server does not have. Which one should be kept?", "La version d'ici a des modifications que le serveur n'a pas. Laquelle garder ?"),
    ("merge", "Merge…", "Fusionner…"),
    ("keep_mine", "Send mine", "Envoyer la mienne"),
    ("take_theirs", "Take the server's", "Prendre celle du serveur"),
    ("cancel", "Cancel", "Annuler"),
    ("mine", "Mine", "La mienne"),
    ("no_merge", "These versions cannot be merged line by line", "Ces versions ne peuvent pas être fusionnées ligne par ligne"),
    ("host", "user@machine or user@machine:/path", "utilisateur@machine ou utilisateur@machine:/chemin"),
    ("connect", "Connect", "Se connecter"),
    ("connecting", "Connecting to", "Connexion à"),
    ("loading", "Loading from", "Chargement depuis"),
    ("connected", "connected", "connectée"),
    ("disconnect", "Disconnect", "Se déconnecter"),
    ("machines", "Machines", "Machines"),
    ("no_machine", "None yet. Type an address above, or write a machine down with +.", "Aucune pour l'instant. Tapez une adresse ci-dessus, ou enregistrez une machine avec +."),
    ("favorites", "Favorites", "Favoris"),
    ("config", "From ~/.ssh/config", "De ~/.ssh/config"),
    ("add_machine", "New machine…", "Nouvelle machine…"),
    ("edit_machine", "Edit the machine", "Modifier la machine"),
    ("save_machine", "Save this machine…", "Enregistrer cette machine…"),
    ("machine_help", "How to reach it over SSH", "Comment la joindre par SSH"),
    ("edit", "Edit…", "Modifier…"),
    ("delete", "Delete…", "Supprimer…"),
    ("remove", "Remove from the list", "Retirer de la liste"),
    ("name", "Name", "Nom"),
    ("name_example", "Production", "Production"),
    ("address", "Address", "Adresse"),
    ("address_example", "example.com or 192.168.1.10", "exemple.fr ou 192.168.1.10"),
    ("port", "Port", "Port"),
    ("user", "User", "Utilisateur"),
    ("user_example", "The one of ~/.ssh/config, or yours", "Celui de ~/.ssh/config, ou le vôtre"),
    ("key", "Private key", "Clé privée"),
    ("key_example", "Those of ~/.ssh and of the agent", "Celles de ~/.ssh et de l'agent"),
    ("jump", "Through another machine (bastion)", "En passant par une autre machine (bastion)"),
    ("jump_example", "user@bastion.example.com:22", "utilisateur@bastion.exemple.fr:22"),
    ("first_folder", "First folder", "Premier dossier"),
    ("password_help", "If the machine wants a password, it is asked when you connect. You can have it kept in the keychain of the system, never in a file.", "Si la machine veut un mot de passe, il est demandé à la connexion. Vous pouvez le faire garder dans le trousseau du système, jamais dans un fichier."),
    ("forget_password", "Forget the password kept", "Oublier le mot de passe gardé"),
    ("bad_machine", "Give an address, and a port between 1 and 65535 if there is one", "Donnez une adresse, et un port entre 1 et 65535 s'il y en a un"),
    ("save", "Save", "Enregistrer"),
    ("save_connect", "Save and connect", "Enregistrer et se connecter"),
    ("delete_machine", "Delete the machine “{}” and the password kept for it? Nothing is deleted on the machine itself.", "Supprimer la machine « {} » et le mot de passe gardé pour elle ? Rien n'est supprimé sur la machine elle-même."),
    ("new_machine", "A machine seen for the first time", "Une machine vue pour la première fois"),
    ("new_machine_text", "This computer has never connected to this machine. Its fingerprint is:", "Cet ordinateur ne s'est jamais connecté à cette machine. Son empreinte est :"),
    ("new_machine_help", "If you can, compare it with the one your host or your administrator gives. Once trusted, you are warned if it ever changes.", "Si possible, comparez-la avec celle donnée par votre hébergeur ou votre administrateur. Une fois acceptée, vous serez averti si elle change."),
    ("trust", "Trust", "Faire confiance"),
    ("refuse", "Refuse", "Refuser"),
    ("accept", "Accept", "Accepter"),
    ("password", "Password", "Mot de passe"),
    ("passphrase", "Passphrase of the key", "Phrase secrète de la clé"),
    ("question", "The machine asks", "La machine demande"),
    ("remember", "Keep it in the keychain of the system", "Le garder dans le trousseau du système"),
    ("continue", "Continue", "Continuer"),
    ("no_keychain", "The system has no keychain open: the password was not kept", "Aucun trousseau du système n'est ouvert : le mot de passe n'a pas été gardé"),
    ("refused", "The machine refused: wrong password, or a key it does not know", "La machine a refusé : mauvais mot de passe, ou clé qu'elle ne connaît pas"),
    ("not_trusted", "Not connected: the fingerprint of the machine was not accepted", "Pas de connexion : l'empreinte de la machine n'a pas été acceptée"),
    ("host_changed", "Careful: this is not the machine that was known under this address. It may have been reinstalled, or someone may be in between. Nothing was sent. If the change is expected, remove the old fingerprint with ssh-keygen -R.", "Attention : ce n'est pas la machine connue à cette adresse. Elle a pu être réinstallée, ou quelqu'un s'interpose. Rien n'a été envoyé. Si ce changement est normal, retirez l'ancienne empreinte avec ssh-keygen -R."),
    ("stopped", "Given up", "Abandonné"),
    ("no_shell", "This machine gives access to its files only (SFTP)", "Cette machine ne donne accès qu'à ses fichiers (SFTP)"),
    ("exists", "There is already something with this name", "Il y a déjà quelque chose à ce nom"),
    ("denied", "Permission denied by the machine", "Accès refusé par la machine"),
    ("add", "Add", "Ajouter"),
    ("refresh", "Refresh", "Actualiser"),
    ("terminal", "Terminal here", "Terminal ici"),
    ("terminal_tab", "Remote Terminal", "Terminal distant"),
    ("more", "More", "Plus"),
    ("favorite_on", "Add to the favorites", "Ajouter aux favoris"),
    ("favorite_off", "Remove from the favorites", "Retirer des favoris"),
    ("by_name", "Sort by name", "Trier par nom"),
    ("by_date", "Sort by date", "Trier par date"),
    ("by_size", "Sort by size", "Trier par taille"),
    ("dots", "Hidden files", "Fichiers cachés"),
    ("type_path", "Type the path", "Taper le chemin"),
    ("filter", "Filter this folder", "Filtrer ce dossier"),
    ("find", "Search below", "Dans les sous-dossiers"),
    ("grep", "In the files", "Dans le texte"),
    ("searching", "Searching", "Recherche de"),
    ("found", "found for", "trouvé(s) pour"),
    ("none", "Nothing here with this name", "Rien à ce nom ici"),
    ("new_file", "New file…", "Nouveau fichier…"),
    ("new_folder", "New folder…", "Nouveau dossier…"),
    ("send_file", "Send a file…", "Envoyer un fichier…"),
    ("send_folder", "Send a folder…", "Envoyer un dossier…"),
    ("open", "Open", "Ouvrir"),
    ("download", "Download to…", "Télécharger vers…"),
    ("downloaded", "Downloaded:", "Téléchargé :"),
    ("copy_path", "Copy the path", "Copier le chemin"),
    ("copying", "Copying", "Copie de"),
    ("rename", "Rename", "Renommer"),
    ("create", "Create", "Créer"),
    ("bad_name", "Give a name without /", "Donnez un nom sans /"),
    ("deleting", "Deleting", "Suppression de"),
    ("delete_file", "Delete {} on the machine? This cannot be undone.", "Supprimer {} sur la machine ? C'est définitif."),
    ("delete_folder", "Delete the folder {} on the machine, with all it holds? This cannot be undone.", "Supprimer le dossier {} sur la machine, avec tout son contenu ? C'est définitif."),
    ("replace", "“{}” is already there. Replace what it holds?", "« {} » existe déjà. Remplacer son contenu ?"),
    ("units", "B KB MB GB TB", "o Ko Mo Go To"),
    ("point", ".", ","),
    ("years", "{} y ago", "il y a {} an(s)"),
    ("months", "{} mo ago", "il y a {} mois"),
    ("days", "{} d ago", "il y a {} j"),
    ("hours", "{} h ago", "il y a {} h"),
    ("minutes", "{} min ago", "il y a {} min"),
    ("just_now", "just now", "à l'instant"),
    ("close", "Close", "Fermer"),
    ("ended", "ended", "terminé"),
    ("no_terminal", "Open a terminal from the Remote Files panel", "Ouvrez un terminal depuis le panneau Fichiers distants"),
    ("copies", "Copies on this computer", "Copies sur cet ordinateur"),
    ("copies_help", "A remote file is copied here to be edited. The copies that hold changes that were not sent are never deleted.", "Un fichier distant est copié ici pour être modifié. Les copies dont des modifications n'ont pas été envoyées ne sont jamais supprimées."),
    ("drop_copies", "Delete the copies of the closed files", "Supprimer les copies des fichiers fermés"),
    ("dropped", "Copies deleted:", "Copies supprimées :"),
    ("passwords", "Passwords", "Mots de passe"),
    ("passwords_help", "They are in the keychain of the system, each for one machine only.", "Ils sont dans le trousseau du système, chacun pour une seule machine."),
    ("passwords_kept", "Passwords kept:", "Mots de passe gardés :"),
    ("forget_all", "Forget them all", "Tous les oublier"),
];

#[cfg(test)]
mod tests {
    use super::TEXTS;

    #[test]
    fn every_text_exists_in_both_languages_once() {
        let mut keys = std::collections::HashSet::new();
        for (key, en, fr) in TEXTS {
            assert!(!en.is_empty() && !fr.is_empty(), "{key}");
            assert_eq!(en.contains("{}"), fr.contains("{}"), "{key}");
            assert!(keys.insert(key), "{key} is there twice");
        }
    }
}
