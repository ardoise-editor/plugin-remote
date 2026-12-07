//! The texts of the plugin, in English and French.

pub fn t(french: bool, key: &str) -> &'static str {
    let (en, fr) = match key {
        "host" => ("user@host (or user@host:/path/file)", "utilisateur@machine (ou utilisateur@machine:/chemin/fichier)"),
        "folder" => ("Folder", "Dossier"),
        "go" => ("Go", "Aller"),
        "recent" => ("Recent machines", "Machines récentes"),
        "hint" => (
            "Give a machine and a folder: its files open here and go back at each save",
            "Indiquez une machine et un dossier : ses fichiers s'ouvrent ici et repartent à chaque enregistrement",
        ),
        "bad_host" => (
            "Give the machine as user@host (or a name of ~/.ssh/config)",
            "Donnez la machine sous la forme utilisateur@machine (ou un nom de ~/.ssh/config)",
        ),
        "sending" => ("Sending to", "Envoi à"),
        "sent" => ("Sent to", "Envoyé à"),
        "send_failed" => (
            "Not sent to the server (the local copy is saved)",
            "Pas envoyé au serveur (la copie locale est enregistrée)",
        ),
        "not_saved" => (
            "The settings could not be saved",
            "Les réglages n'ont pas pu être enregistrés",
        ),
        "empty" => ("This folder is empty", "Ce dossier est vide"),
        "is_folder" => ("This is a folder", "C'est un dossier"),
        "not_a_file" => ("This is not a file that can be opened", "Ce n'est pas un fichier que l'on peut ouvrir"),
        "missing" => ("There is no such file on the server", "Ce fichier n'existe pas sur le serveur"),
        "too_large" => ("The file is larger than the size allowed in the settings of the plugin", "Le fichier dépasse la taille permise dans les réglages du plugin"),
        "changed" => ("The file changed on the server since it was opened", "Le fichier a changé sur le serveur depuis son ouverture"),
        "cut" => ("The connection was cut: the file on the server was left as it was", "La connexion a été coupée : le fichier du serveur est resté tel quel"),
        "partial" => ("The server could not write the whole file (is its disk full?): make room and save again", "Le serveur n'a pas pu écrire tout le fichier (disque plein ?) : faites de la place et enregistrez à nouveau"),
        "timeout" => ("The server stopped answering", "Le serveur ne répond plus"),
        "conflict" => ("The file is not the same here and on the server", "Le fichier n'est pas le même ici et sur le serveur"),
        "conflict_text" => ("The version here has changes that the server does not have. Which one should be kept?", "La version d'ici a des modifications que le serveur n'a pas. Laquelle garder ?"),
        "merge" => ("Merge…", "Fusionner…"),
        "keep_mine" => ("Send mine", "Envoyer la mienne"),
        "take_theirs" => ("Take the server's", "Prendre celle du serveur"),
        "cancel" => ("Cancel", "Annuler"),
        "mine" => ("Mine", "La mienne"),
        "no_merge" => ("These versions cannot be merged line by line", "Ces versions ne peuvent pas être fusionnées ligne par ligne"),
        _ => ("", ""),
    };
    if french {
        fr
    } else {
        en
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn every_text_exists_in_both_languages() {
        for key in [
            "empty",
            "is_folder",
            "not_a_file",
            "missing",
            "too_large",
            "changed",
            "cut",
            "partial",
            "timeout",
            "conflict",
            "conflict_text",
            "merge",
            "keep_mine",
            "take_theirs",
            "cancel",
            "mine",
            "no_merge",
            "not_saved",
            "host",
            "folder",
            "go",
            "recent",
            "hint",
            "bad_host",
            "sending",
            "sent",
            "send_failed",
        ] {
            assert!(
                !super::t(false, key).is_empty() && !super::t(true, key).is_empty(),
                "{key}"
            );
        }
    }
}
