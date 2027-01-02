import { zhCN } from "./zh-CN";

export const fr: typeof zhCN = {
    ...zhCN,
    ov_addr_copy_failed: "Failed to copy local address",
    vp_filter_checking: "Checking…",
    ov_recent_sync: "Synchronisation récente",
    ov_recent_sync_clear: "Effacer",
    ov_recent_sync_clear_failed: "Failed to clear recent sync history",
    ov_recent_sync_empty: "Aucune activité de synchronisation récente",
    ov_recent_sync_completed: "Synchronisation terminée",
    ov_recent_sync_backfill: "Rattrapage d'historique",
    ov_recent_sync_already: "Déjà vu",
    ov_recent_sync_failed: "Erreur de synchronisation",
    ov_recent_sync_open_mapping_tip:
        "Ouvrir le mappage d'ID Bangumi pour ajouter une règle",
    ov_recent_sync_search_bangumi: "Rechercher {target} sur Bangumi",
    ov_recent_sync_open_link_tip: "Ouvrir le lien",
    ov_recent_sync_multi_bgm: "{count} fiches Bangumi",
    ov_recent_sync_movie: "Film",
    ov_recent_sync_backfill_eps: "Complété {range}",
    ov_recent_sync_plus_eps: "Complété {count} ép.",
    ov_recent_sync_plus_eps_one: "Complété {count} ép.",
    sys_notifications: "Notifications",
    sys_sync_notify_mode: "Notifications de résultat de synchronisation",
    sys_sync_notify_mode_desc:
        "Contrôle l'affichage des notifications de bureau pour les résultats de synchronisation Bangumi / Trakt (regroupés en une seule fenêtre par session au maximum)",
    sys_local_playback_history: "Historique de lecture local",
    sys_local_playback_history_desc:
        "Enregistrer les lectures terminées sans résultat de synchronisation dans l'historique local",
    sys_sync_notify_off: "Désactivé",
    sys_sync_notify_failure_only: "Échecs uniquement",
    sys_sync_notify_all: "Tous les résultats",

    // App
    app_name: "Kiseki",

    // Common
    add: "Ajouter",
    add_placeholder: "Saisissez puis appuyez sur Entrée pour ajouter",
    open_dir: "Ouvrir le dossier",
    loading: "Chargement de la configuration…",

    // Overview
    page_overview: "Aperçu",
    ov_service: "Service local",
    ov_running: "En cours",
    ov_stopped: "Arrêté",
    ov_port: "Port",
    ov_port_desc: "Adresse d'écoute locale",
    ov_uptime: "Temps de fonctionnement",
    ov_uptime_desc: "Depuis le démarrage du service",
    ov_address: "Adresse",
    ov_address_desc: "Localhost uniquement",
    ov_config: "Paramètres",
    ov_config_file: "Fichier de configuration",
    ov_config_file_desc: "Afficher ou ouvrir dans un éditeur externe",
    ov_edit_config: "Modifier la configuration",
    ov_restart: "Redémarrer le service",
    ov_restart_desc:
        "Arrêter le service, libérer les ressources, puis redémarrer avec la dernière configuration",
    ov_about: "À propos",
    ov_about_desc: "Informations de version et crédits open source",
    ov_view: "Afficher",
    ov_start: "Démarrer",
    ov_stop: "Arrêter",

    // Toasts
    toast_started: "Service démarré sur le port {port}",
    toast_stopped: "Service arrêté",
    toast_restarted: "Service redémarré sur le port {port}",
    toast_start_failed: "Échec du démarrage du service",
    toast_stop_failed: "Échec de l'arrêt du service",
    toast_restart_failed: "Échec du redémarrage du service",
    toast_open_failed: "Échec de l'ouverture",
    sync_not_configured: "Pas encore configuré — renseignez d'abord les champs",

    // Player
    page_player: "Lecteur",
    pl_type: "Type de lecteur",
    pl_type_desc: "Choisir un lecteur multimédia local",
    pl_startup: "Options de lancement",
    pl_fullscreen: "Plein écran",
    pl_fullscreen_desc: "Démarrer le lecteur en mode plein écran",
    pl_mute: "Démarrer en silence",
    pl_mute_desc: "Lancer en sourdine (mpv --mute=yes)",
    pl_pretty_title: "Titre élégant",
    pl_pretty_title_desc: "Ajouter le nom du serveur au titre de la fenêtre du lecteur",
    pl_kill_start: "Quitter au démarrage",
    pl_kill_start_desc: "Terminer les processus du lecteur existants au démarrage",
    pl_path: "Chemin du lecteur",
    pl_path_desc: "Facultatif — laissez vide pour utiliser le lecteur du PATH système",
    pl_browse: "Parcourir…",
    pl_path_error: "Chemin introuvable — veuillez vérifier la saisie",
    pl_progress_support:
        "Rapport de progression : mpv / IINA sont entièrement pris en charge — mises à jour en direct pendant la lecture, position de reprise réécrite à la sortie, marquage comme vu, synchronisation Trakt / Bangumi et suivi par épisode. Les autres lecteurs n'écrivent que la position finale et synchronisent à la sortie, sans rapport en direct pendant la lecture ; VLC lit toute la saison en continu, MPC et dandanplay sont à épisode unique, et la relecture de position de PotPlayer est réservée à Windows",
    pl_playback: "Lecture et marquage",
    pl_completion_percent: "Seuil de fin de lecture (%)",
    pl_completion_percent_desc:
        "Marquer comme vu et synchroniser avec Bangumi / Trakt dès que la progression atteint ou dépasse ce pourcentage ; en dessous, la position est enregistrée pour reprendre (90 % par défaut, de 1 à 100).",
    pl_completion_percent_invalid: "Le seuil de fin de lecture doit être entre 1 et 100",
    pl_resume_rewind_sec: "Retour en arrière à la reprise (s)",
    pl_resume_rewind_sec_desc:
        "Secondes retirées lors de l'enregistrement d'une position de reprise incomplète ; 0 enregistre la position d'arrêt exacte (2 par défaut, de 0 à 60).",
    pl_resume_rewind_sec_invalid:
        "Le retour en arrière à la reprise doit être entre 0 et 60 secondes",
    pl_chapters_priority: "Injection des chapitres cloud (mpv)",
    pl_chapters_priority_desc:
        "Contrôle l'injection dans mpv des marqueurs d'intro, de générique et de chapitres d'Emby/Jellyfin : conserver les chapitres intégrés et n'injecter que s'il n'y en a aucun (par défaut), toujours écraser avec les chapitres cloud, ou désactiver.",
    pl_chapters_priority_fallback: "Intégrés d'abord (repli)",
    pl_chapters_priority_override: "Cloud d'abord (écraser)",
    pl_chapters_priority_off: "Désactivé",

    // Version prefer
    page_vp: "Préférence de version",
    vp_priority: "Ordre de priorité des versions",
    vp_keywords: "Étiquettes de version",
    vp_keywords_desc:
        "Lorsque plusieurs fichiers existent pour le même épisode, celui dont le chemin correspond à l'étiquette la plus haute dans la liste est sélectionné. Exemple : « TeamX → GroupA → StreamB » — si les trois versions sont disponibles, TeamX est choisi ; sinon GroupA ; etc.",
    vp_keywords_placeholder: "ex. TeamX, GroupA, StreamB",
    vp_playlist: "Appliquer à la liste de lecture",
    vp_playlist_desc:
        "Utiliser la priorité de version lors de la création de la liste de lecture",
    vp_subtitle: "Préférence de sous-titres",
    vp_sub_priority: "Priorité des sous-titres",
    vp_sub_priority_desc:
        "Faire correspondre les mots-clés des pistes de sous-titres dans l'ordre",
    vp_sub_priority_placeholder: "ex. Simplifié, CHS",
    vp_sub_extract: "Extraction de sous-titres entre versions",
    vp_sub_extract_desc:
        "Extraire les sous-titres d'autres versions lorsqu'aucun n'est trouvé dans la version actuelle",
    vp_sub_extract_placeholder: "ex. CHS, Simplifié",
    vp_limits: "Limites de la liste de lecture",
    vp_max_eps: "Épisodes max par session",
    vp_max_eps_desc:
        "Les épisodes sont tronqués une fois cette limite atteinte ; 0 ou vide signifie illimité (recommandé : 10–100)",
    vp_filter: "Empreinte de version",
    vp_filter_desc:
        "Extrait les caractéristiques de version du chemin du fichier en cours de lecture comme « empreinte ». Seuls les épisodes dont le chemin correspond exactement au même ensemble de caractéristiques sont ajoutés à la liste de lecture, fixant ainsi toute la saison à la même version. Exemple : si le regex correspond à « TeamX » et « 1080p » dans le fichier actuel, seuls les épisodes contenant ces deux mots sont inclus (vide = désactivé)",
    vp_filter_placeholder: "ex. |TeamX|1080p|CHS",
    vp_filter_valid: "Regex valide",
    vp_filter_invalid: "Regex invalide",

    // Network
    page_network: "Réseau",
    net_proxy_http: "Proxy HTTP",
    net_proxy_https: "Proxy HTTPS",
    net_proxy_socks5: "Proxy SOCKS5",
    net_proxy_desc:
        "Saisir uniquement host:port ; coller une URL complète pour détection auto du schéma ; vide = désactivé",
    net_proxy_https_desc:
        "Utilisé pour les connexions chiffrées (HTTPS) ; si vide, se replie sur le proxy HTTP ; même format que HTTP",
    net_proxy_socks5_desc:
        "Achemine tout le trafic de protocoles ; idéal pour les réseaux sans tunnel HTTP ; laisser vide pour désactiver",
    net_proxy_enabled: "Activer le proxy",
    net_proxy_enabled_desc:
        "Désactivé, l'URL est conservée mais toutes les connexions sont directes ; les IP privées (192.168.x, 10.x…) sont toujours contournées automatiquement",
    net_skip_tls: "Ignorer la vérification TLS",
    net_skip_tls_desc: "Pour les serveurs multimédias auto-signés — non sécurisé",
    net_redirect: "Détection des redirections",
    net_redirect_hosts: "Hôtes à sonder pour les redirections",
    net_redirect_hosts_desc:
        "Les URL de flux de ces hôtes sont sondées pour les redirections 30x avant d'être transmises au lecteur (vide par défaut)",

    // System
    page_system: "Système",
    sys_appearance: "Apparence",
    sys_theme: "Thème",
    sys_theme_desc: "Clair, sombre ou suivre le système",
    sys_lang: "Langue",
    sys_lang_desc: "Langue d'affichage de l'interface",
    sys_theme_system: "Système",
    sys_theme_light: "Clair",
    sys_theme_dark: "Sombre",
    sys_lang_system: "Système",
    sys_display: "Affichage",
    sys_font_size: "Taille de police",
    sys_font_size_desc: "Ajuster la taille du texte de l'interface",
    sys_zoom: "Échelle de l'interface",
    sys_zoom_desc: "Zoom global HiDPI / haute résolution — DPR actuel : {dpr}",
    sys_font: "Police de l'interface",
    sys_font_desc: "Choisir la police de l'interface",
    sys_font_default: "Par défaut (system-ui)",
    sys_startup: "Démarrage",
    sys_autostart: "Lancer à la connexion",
    sys_autostart_desc: "Démarrer automatiquement l'application après la connexion",
    sys_silent_start: "Démarrage silencieux",
    sys_silent_start_desc:
        "Démarrer masqué dans la zone de notification à la connexion ; le lancement manuel affiche toujours la fenêtre principale",
    sys_service: "Local Service",
    sys_listen_port: "Listen Port",
    sys_listen_port_desc:
        "Port used by the browser userscript to reach the local service. Changing it restarts the service automatically and must match the userscript port.",
    sys_listen_port_invalid: "Port must be between 1 and 65535; corrected automatically",
    sys_logs_title: "Journaux",
    sys_log_level: "Niveau de journalisation",
    sys_log_level_desc:
        "Réglez sur Debug pour une sortie plus détaillée lors du dépannage",
    sys_log_max_size: "Taille max du journal (Mo)",
    sys_log_max_size_desc:
        "Basculer vers un nouveau fichier dès que le fichier actuel dépasse cette taille (20–200 Mo)",
    sys_log_max_size_capped: "Limité au maximum de 200 Mo",
    sys_log_max_size_floored: "Augmenté au minimum de 20 Mo",
    sys_log_max_files: "Nombre max de fichiers journaux",
    sys_log_max_files_desc:
        "Nombre de fichiers journaux à conserver (1–14) ; le plus ancien est supprimé",
    sys_log_max_files_capped: "Limité au maximum de 14 fichiers",
    sys_log_mask: "Masquer les jetons sensibles",
    sys_log_mask_desc:
        "Remplacer le texte sensible dans les journaux par des espaces réservés",
    sys_cache: "Cache",
    sys_cache_size: "Taille actuelle du cache",
    sys_cache_size_desc:
        "Espace disque utilisé par les journaux et autre cache d'exécution",
    sys_cache_clear: "Vider le cache",
    sys_cache_clear_desc: "Vider les fichiers journaux pour libérer de l'espace disque",
    cache_confirm_title: "Vider le cache",
    cache_confirm_message:
        "Le service doit être arrêté avant de vider le cache, sinon les journaux en cours d'écriture risquent de devenir incohérents. Confirmez que le service est arrêté et continuer ?",
    cache_confirm_ok: "Vider",
    cache_confirm_cancel: "Annuler",
    cache_stop_first: "Arrêtez le service avant de vider le cache",
    cache_cleared: "Cache vidé, {size} libérés",
    sys_general: "Général",
    sys_about: "À propos",
    sys_about_desc: "Informations de version et crédits open source",
    sys_download: "Téléchargements",
    sys_speed_limit: "Limite de vitesse (Mio/s)",
    sys_speed_limit_desc:
        "Limite la bande passante utilisée par les téléchargements et la mise en cache de préchargement (Mio/s) ; 0 = illimité",
    sys_download_note:
        "Le préchargement et le mode téléchargement sont déclenchés par les commandes du userscript du navigateur, et non basculés ici : « mettre en cache pendant la lecture » du script correspond au préchargement et « télécharger uniquement » au mode téléchargement ; le mode téléchargement nécessite également que le compte de votre serveur multimédia autorise les téléchargements de ressources",
    sys_trakt: "Scrobbling Trakt.tv",
    sys_trakt_sync_note:
        "À la fin de la lecture, votre visionnage est synchronisé automatiquement avec Trakt : atteindre environ 80 % ou plus marque l'épisode comme vu, en dessous il reste non marqué ; les autres épisodes de la même saison déjà terminés sur votre serveur multimédia sont également marqués, sans dupliquer ceux déjà présents. En dessous de 80 %, votre position est mémorisée pour reprendre plus tard, et l'épisode suivant apparaît dans « Continuer à regarder » ; revoir le même épisode l'enregistre à nouveau — l'autorisation d'un court intervalle est contrôlée par le commutateur « autoriser les doublons » ci-dessous.",
    sys_trakt_enabled: "Activer la synchro Trakt",
    sys_trakt_enabled_desc:
        "Désactivé, aucune donnée de visionnage n’est synchronisée vers Trakt",
    sys_trakt_setup_copy_failed:
        "Échec de la copie — veuillez sélectionner et copier manuellement",
    sys_trakt_id: "ID client",
    sys_trakt_id_desc:
        "Facultatif : laissez vide pour utiliser la connexion intégrée Kiseki ; à remplir uniquement pour votre propre application Trakt",
    sys_trakt_id_placeholder: "Facultatif : Client ID de votre propre application Trakt",
    sys_trakt_secret: "Secret client",
    sys_trakt_secret_desc:
        "Facultatif : uniquement pour votre propre application Trakt confidentielle ; laissez vide pour la connexion par code d'appareil sans clé",
    sys_trakt_secret_placeholder:
        "Facultatif : Client Secret de votre propre application",
    sys_trakt_host: "Activer l'hôte",
    sys_trakt_host_desc:
        "Mots-clés d'hôtes séparés par des virgules, vide pour désactiver；ex. emby.local, 192.168.1",
    sys_trakt_host_placeholder: "ex. localhost, 192.168., emby.example.com",
    sys_trakt_dup: "Autoriser le marquage en double",
    sys_trakt_dup_desc:
        "Activé, chaque achèvement re-marque le même épisode/film ; désactivé, une déduplication limitée s'applique : le même élément terminé à nouveau dans la fenêtre de limitation définie ci-dessous n'est marqué qu'une fois (les épisodes antérieurs rattrapés sont toujours dédupliqués)",
    sys_trakt_dup_throttle: "Limitation du marquage en double (secondes)",
    sys_trakt_dup_throttle_desc:
        "Actif lorsque « Autoriser le marquage en double » est désactivé : le même élément terminé à nouveau dans ce nombre de secondes n'est enregistré qu'une fois. Minimum 120 s",
    sys_trakt_dup_throttle_invalid:
        "La limitation doit être entre 0 et 2 592 000 secondes (30 jours) ; corrigée automatiquement",
    sys_bangumi: "Suivi Bangumi.tv",
    sys_bangumi_sync_note:
        "À la fin de la lecture, votre visionnage est synchronisé automatiquement avec Bangumi : atteindre ≥ 80 % marque l'épisode en cours comme vu, en dessous il reste non marqué ; les autres épisodes de la même saison déjà terminés sur votre serveur multimédia sont également ajoutés, sans doublon. S'il n'y a rien à marquer (< 80 % et aucun historique), l'œuvre est mise en « en cours de visionnage » uniquement si la durée de lecture effective est ≥ 20 secondes, sinon elle est ignorée pour éviter les ajouts accidentels.",
    sys_bangumi_enabled: "Activer la synchro Bangumi",
    sys_bangumi_enabled_desc:
        "Désactivé, aucune donnée de visionnage n’est synchronisée vers Bangumi",
    sys_bangumi_host: "Activer l'hôte",
    sys_bangumi_host_desc:
        "Mots-clés d'hôtes séparés par des virgules, vide pour désactiver；ex. emby.local, 192.168.1",
    sys_bangumi_host_placeholder: "ex. localhost, 192.168., emby.example.com",
    sys_bangumi_user: "Nom d'utilisateur / UID",
    sys_bangumi_user_desc:
        "Nom d'utilisateur bgm.tv ou les chiffres dans bgm.tv/user/123456",
    sys_bangumi_user_placeholder: "ex. 123456",
    sys_bangumi_token: "Jeton d'accès",
    sys_bangumi_token_desc:
        "Généré sur next.bgm.tv/demo/access-token — laissez vide pour désactiver",
    sys_bangumi_token_placeholder: "Laissez vide pour désactiver Bangumi",
    sys_bangumi_private: "Collection privée",
    sys_bangumi_private_desc:
        "Masquer les entrées nouvellement synchronisées de votre profil public",
    sys_bangumi_genres: "Filtre de genres",
    sys_bangumi_genres_desc:
        "Regex comparée aux genres de la série ; seules les séries correspondantes sont synchronisées",
    sys_bangumi_genres_placeholder: "动画|anime",
    sys_bangumi_map: "Mappage d'ID",
    sys_bangumi_map_desc:
        "Épingler une série ou un film tmdb/imdb/tvdb à un sujet Bangumi précis ; priorité absolue. Trois formats de saison : saison entière (S4), plage d'épisodes fermée (S5E1~S5E50, épisodes 1–50 uniquement), plage ouverte (S5E51++, à partir de l'épisode 51). E±N à droite décale l'index local vers le numéro de tri Bangumi. Exemples : tmdb:10000|type:tv|S4 -> bgm:20000|E+59 ; tmdb:10000|type:tv|S5E1~S5E50 -> bgm:20001 ; tmdb:10000|type:tv|S5E51++ -> bgm:20002 ; tmdb:10001|type:movie -> bgm:30000. Sans type, déduit de la saison (une saison signifie TV, sinon film)",
    map_placeholder: "tmdb:10000|type:tv|S4 -> bgm:20000|E+59",
    map_check: "Vérifier et ajouter",
    map_remove: "Supprimer",
    map_copy: "Copier",
    map_group_add: "Nouveau groupe",
    map_group_name_placeholder: "Nom du groupe",
    map_group_add_confirm: "Créer",
    map_group_delete: "Supprimer le groupe",
    map_group_delete_confirm:
        "Supprimer le groupe « {name} » et toutes ses correspondances ?",
    map_item_delete_title: "Supprimer l'entrée",
    map_item_delete_confirm: "Supprimer cette entrée ?\n{entry}",
    map_group_default_label: "Par défaut",
    map_export: "Exporter",
    map_export_done: "Correspondances exportées",
    map_import: "Importer",
    map_import_prefer: "Préférer l'importé (écraser les conflits locaux)",
    map_import_done: "Import terminé : {added} ajoutées, {replaced} remplacées",
    map_import_url: "Importer depuis une URL",
    map_import_url_placeholder: "https://example.com/bangumi_map.json",
    map_import_url_confirm: "Importer",
    cfg_backup_busy: "Sauvegarde en cours…",
    cfg_write_in_progress:
        "Une autre modification des réglages est en cours d'enregistrement — réessayez dans un instant",
    cfg_importing: "Importation…",
    bgm_auto_mark_subject_watched: "Marquer comme vu automatiquement",
    bgm_auto_mark_subject_watched_desc:
        "Marque automatiquement toute la fiche comme vue lorsque tous ses épisodes principaux sont marqués comme vus",
    bgm_history_follow_media_server: "L'historique suit le serveur multimédia",
    bgm_history_follow_media_server_desc:
        "Lorsqu'une saison du serveur multimédia correspond à plusieurs collections Bangumi, les collections antérieures marquées comme lues par le serveur sont également complétées. Désactivé : seule la collection de l'épisode en cours est complétée.",
    bgm_date_preference: "Date de diffusion pour l'association des épisodes",
    bgm_date_preference_desc:
        "Source de la date de diffusion utilisée pour associer précisément les épisodes lorsque les saisons du serveur multimédia diffèrent des collections Bangumi (arcs découpés, films ou longues séries continues). TMDB corrige les numéros d'épisode erronés dus aux métadonnées locales.",
    bgm_date_preference_emby: "Serveur multimédia (par défaut)",
    bgm_date_preference_tmdb: "TMDB",
    bgm_mark_watching: "Marquer comme en cours",
    bgm_mark_watching_desc:
        "Activé : un visionnage partiel marque l'œuvre comme en cours. Désactivé : le statut se met à jour uniquement après un épisode complet.",
    map_err_empty: "Saisissez un mappage",
    map_err_format: "Mal formé — attendu « LHS -> RHS »",
    map_err_provider: "Source inconnue ; seuls tmdb / imdb / tvdb sont pris en charge",
    map_err_provider_id: "ID incorrect (tmdb/tvdb numérique, imdb commence par tt)",
    map_err_type: "type doit être tv ou movie",
    map_err_season: "Saison incorrecte ; un entier positif comme S4 est attendu",
    map_err_ep_range:
        "Plage d'épisodes incorrecte ; utilisez S5E106~S5E157 (fermée) ou S5E158++ (ouverte) ; le début ne peut pas dépasser la fin",
    map_err_subject: "ID de sujet Bangumi incorrect ; un entier positif est attendu",
    map_err_offset:
        "Décalage d'épisode incorrect ; un entier comme E+59 ou E-3 est attendu",
    map_err_movie_season: "Un film ne peut pas porter de décalage de saison ou d'épisode",
    map_err_duplicate: "Un mappage identique existe déjà",
    sync_refresh: "Actualiser l'autorisation",
    sync_refreshing: "Actualisation…",
    sync_authorize_opened:
        "Page d'autorisation ouverte — terminez-la dans votre navigateur",
    sync_auth_valid: "L'autorisation est valide",
    sync_start_service_first: "Démarrez d'abord le service",
    sync_refresh_confirm_title: "Actualiser l'autorisation",
    sync_refresh_confirm_message:
        "Actualiser manuellement l'autorisation maintenant ? Si le jeton actuel est invalide, la page d'autorisation s'ouvrira dans votre navigateur.",
    sync_refresh_confirm_ok: "Actualiser",
    sync_test: "Vérifier l'autorisation",
    sync_test_desc: "Vérifier si les identifiants actuels fonctionnent",
    sync_testing: "Vérification…",
    sync_test_ok: "L'autorisation fonctionne",
    sync_test_fail:
        "Échec de l'autorisation — la configuration est peut-être incorrecte ou pas encore autorisée. Cliquez sur « Actualiser l'autorisation » en haut à droite.",
    sync_incomplete:
        "Configuration incomplète — renseignez les champs requis avant de vérifier",

    // Config tab (config file + backup / restore / reset / update)
    page_config: "Configuration",
    cfg_file_title: "Fichier de configuration",
    cfg_backup_title: "Sauvegarde et restauration",
    cfg_backup_now: "Sauvegarder maintenant",
    cfg_backup_now_desc:
        "Empaqueter la configuration actuelle dans une sauvegarde zip horodatée",
    cfg_backup_done: "Configuration sauvegardée",
    cfg_backup_list: "Sauvegardes",
    cfg_backup_list_desc: "Jusqu'à 5 sauvegardes sont conservées — {count} actuellement",
    cfg_backup_empty: "Aucune sauvegarde pour l'instant",
    cfg_view: "Afficher",
    cfg_restore: "Restaurer",
    cfg_delete: "Supprimer",
    cfg_import: "Importer une sauvegarde",
    cfg_import_desc:
        "Importer et restaurer la configuration depuis un fichier zip externe",
    cfg_restore_done: "Configuration restaurée",
    cfg_restore_confirm_title: "Restaurer la configuration",
    cfg_restore_confirm_message:
        "Écraser la configuration actuelle avec la sauvegarde « {name} » ? Cette action est irréversible.",
    cfg_restore_progress_title: "Restauration de la configuration",
    cfg_restore_progress_message:
        "La configuration est en cours d'écriture et d'application au service local. Laissez l'application ouverte jusqu'à la fin.",
    cfg_restore_progress_label: "Application de la configuration {progress}%",
    cfg_restore_progress_waiting: "Finalisation de l'application de la configuration…",
    cfg_restore_failed_title: "Échec de la restauration",
    cfg_restore_error_ack: "OK",
    cfg_restore_error_read:
        "Le fichier de sauvegarde n'a pas pu être lu. Vérifiez qu'il existe toujours et est accessible.",
    cfg_restore_error_zip:
        "Le fichier de sauvegarde n'a pas pu être analysé. Choisissez un zip de sauvegarde de configuration valide.",
    cfg_restore_error_missing_config:
        "Le contenu de configuration est absent de la sauvegarde. Choisissez le bon fichier de sauvegarde.",
    cfg_restore_error_invalid_config:
        "Le format de la configuration sauvegardée est invalide. Votre configuration actuelle n'a pas été écrasée.",
    cfg_restore_error_write:
        "La configuration n'a pas pu être écrite. Vérifiez l'espace disque et les autorisations, puis réessayez.",
    cfg_restore_error_apply:
        "La configuration a été écrite, mais n'a pas pu être appliquée au service local. Redémarrez l'application et vérifiez la configuration.",
    cfg_restore_error_internal:
        "La tâche de restauration s'est arrêtée de manière inattendue. Redémarrez l'application et réessayez.",
    cfg_restore_error_generic:
        "La configuration n'a pas pu être restaurée. Réessayez plus tard.",
    cfg_import_confirm_title: "Importer et restaurer la configuration",
    cfg_import_confirm_message:
        "Importer cette sauvegarde et écraser la configuration actuelle ? Cette action est irréversible.",
    cfg_delete_confirm_title: "Supprimer la sauvegarde",
    cfg_delete_confirm_message: "Supprimer la sauvegarde « {name} » ?",
    cfg_reset_title: "Réinitialisation",
    cfg_reset: "Réinitialiser aux valeurs par défaut",
    cfg_reset_desc: "Rétablir tous les paramètres à leurs valeurs par défaut",
    cfg_reset_done: "Configuration réinitialisée aux valeurs par défaut",
    cfg_reset_confirm_title: "Réinitialiser la configuration",
    cfg_reset_confirm_message:
        "Réinitialiser à la configuration par défaut ? La configuration actuelle sera écrasée — cette action est irréversible.",
    cfg_update_title: "Mise à jour",
    cfg_update_auto: "Vérifier automatiquement les mises à jour",
    cfg_update_auto_desc:
        "Vérifier les nouvelles versions sur GitHub au démarrage et afficher un indice dans l'aperçu",
    cfg_update_channel: "Canal de mise à jour",
    cfg_update_channel_desc:
        "Stable suit les versions upstream ; Nightly suit les builds de développement tout en signalant les versions stables upstream plus récentes",
    cfg_update_channel_stable: "Stable",
    cfg_update_channel_nightly: "Nightly",
    cfg_update_check: "Vérifier maintenant",
    cfg_update_check_desc:
        "Vérifier dès maintenant sur GitHub si une version plus récente est disponible",
    cfg_update_checking: "Vérification…",
    cfg_update_check_failed:
        "Impossible de vérifier les mises à jour. Veuillez réessayer plus tard.",
    cfg_update_available: "Nouvelle version v{version} trouvée",
    cfg_update_latest: "Vous utilisez la dernière version v{version}",
    cfg_update_current_ver: "Version actuelle",
    cfg_update_latest_ver: "Dernière version",
    cfg_update_up_to_date: "À jour",
    cfg_update_install: "Télécharger et installer",

    // Update banner (overview)
    ov_update_available: "Nouvelle version v{version} disponible",
    ov_update_action: "Installer la mise à jour",
    ov_update_dismiss: "Ignorer cette version",
    ov_update_downloading: "Téléchargement de la mise à jour…",
    ov_update_failed: "Échec de la mise à jour",
    ov_update_rate_limited:
        "Limite de requêtes GitHub atteinte. Réessayez plus tard ou changez de nœud réseau.",
    ov_update_checksum_mismatch:
        "Échec de la vérification d’intégrité du paquet (SHA-256 incompatible). Installation annulée ; veuillez réessayer.",
    ov_update_extracting: "Extraction de la mise à jour…",
    ov_update_installing: "Installation de la nouvelle version…",
    ov_update_completed: "Mis à jour vers {version}",
    ov_update_in_progress: "Mise à jour déjà en cours",
    sys_privacy: "Confidentialité",
    sys_no_progress: "Désactiver le rapport de progression en temps réel",
    sys_no_progress_desc:
        "Aucun heartbeat de progression vers Emby/Jellyfin pendant la lecture ; à la sortie, la position finale est signalée sous le seuil de complétion, sinon l’élément est marqué comme vu",
    sys_brand_logo: "Afficher l’en-tête de marque",
    sys_brand_logo_desc:
        "Masque le nom de marque à côté de l'icône Kiseki dans la barre supérieure ; l'icône reste le bouton du service local",
    sys_brand_name: "Nom de marque",
    sys_brand_name_desc:
        "Laisser vide pour utiliser automatiquement le nom localisé intégré",
    sys_app_icon: "Icône personnalisée",
    sys_app_icon_desc:
        "Choisir une image PNG pour l'icône de marque dans la fenêtre ; résolution minimale 512x512",
    sys_app_icon_choose: "Choisir une image",
    sys_app_icon_reset: "Réinitialiser",
    sys_app_icon_saved: "Icône mise à jour",
    sys_app_icon_reset_done: "Icône par défaut restaurée",
    sys_app_icon_too_small:
        "La résolution de l'image est trop faible ({size}) ; 512x512 minimum requis",
    sys_app_icon_invalid: "Choisissez une image PNG valide",
    sys_ui_style: "Style visuel",
    sys_ui_style_desc:
        "Style de marque Kiseki (les 12 anciennes palettes restent disponibles)",
    sys_ui_style_classic: "Obsidian",
    sys_ui_style_charcoal: "Charcoal",
    sys_ui_style_slate: "Slate",
    sys_live_backdrop: "Flou d'arrière-plan en temps réel",
    sys_live_backdrop_desc:
        "Désactivé, utilise un matériau statique pour garder un défilement stable ; activé, floute réellement le contenu derrière la fenêtre et demande plus de performances",
    sys_material_blur: "Flou d'arrière-plan",
    sys_material_blur_desc:
        "Ajuste le rayon de flou du matériau ; une valeur plus élevée floute davantage le contenu dessous",
    sys_center_nav: "Centrer la barre latérale",
    sys_center_nav_desc:
        "Centrer verticalement les onglets de la barre latérale en groupe",

    // Log levels
    log_error: "Error — plantages uniquement",
    log_warn: "Warn — conditions anormales",
    log_info: "Info — par défaut, fonctionnement courant",
    log_debug: "Debug — dépannage",
    log_trace: "Trace — détail complet",

    // Logs page
    page_logs: "Journaux",
    logs_app: "Journal de l'app",
    logs_mpv: "Journal mpv",
    logs_filter: "Filtrer…",
    logs_clear: "Effacer",
    logs_clear_confirm: "Confirmer ?",
    logs_clearing: "Effacement…",
    logs_clear_failed: "Échec de l'effacement du journal",
    logs_clear_failed_detail:
        "Échec de l'effacement du journal : {kind}, étape : {stage}, chemin : {path}",
    logs_bottom: "↓ Bas",
    logs_empty: "En attente de la sortie des journaux…",
    logs_no_mpv:
        "Aucun journal mpv trouvé — cliquez sur « Choisir le journal mpv » pour en charger un",
    logs_lines: "lignes",
    logs_lines_one: "ligne",
    logs_loading_older: "Chargement des journaux plus anciens…",
    logs_scroll_older:
        "Faites défiler vers le haut pour charger les journaux plus anciens",
    logs_open_folder: "Ouvrir le dossier des journaux",
    logs_pick_mpv: "Choisir le journal mpv",
    logs_reset_mpv: "Réinitialiser par défaut",
    logs_reset_mpv_title:
        "Revenir au journal mpv par défaut dans le dossier des journaux",
    logs_anon: "Anonyme",
    logs_anon_title:
        "Masquer l'ID d'appareil, les jetons, les IP, l'ID utilisateur, l'hôte de l'URL et les noms d'utilisateur Bangumi / Trakt uniquement dans la vue, pratique pour partager des captures d'écran ; le fichier journal n'est pas modifié — l'expurgation du fichier suit toujours le commutateur « Texte sensible »",

    // About modal
    about_thanks: "Crédits",
    about_thanks_desc: "pour une inspiration sans fin",
    about_version_label: "Version",

    // Autostart toasts
    autostart_on: "Lancement à la connexion activé",
    autostart_off: "Lancement à la connexion désactivé",

    // Font size options
    font_12: "12px (compact)",
    font_13: "13px (par défaut)",
    font_14: "14px (confortable)",
    font_15: "15px (grand)",
    font_16: "16px (très grand)",

    // Download
    page_download: "Téléchargements",
    dl_folder: "Dossier de téléchargement",
    dl_folder_desc: "Laisser vide pour utiliser le dossier système par défaut",
    dl_browse: "Parcourir…",
    dl_placeholder: "",
    dl_path_error: "Le chemin n'existe pas, vérifiez la saisie",

    // Bangumi duplicate throttle
    sys_bangumi_dup: "Autoriser les marquages en double",
    sys_bangumi_dup_desc:
        "Quand activé, re-marque le même épisode/film chaque fois que vous finissez de le regarder ; quand désactivé, la déduplication avec limitation est active : le même élément n'est marqué qu'une fois dans la fenêtre de limitation définie ci-dessous",
    sys_bangumi_dup_throttle: "Délai de limitation des marquages en double (secondes)",
    sys_bangumi_dup_throttle_desc:
        "Actif quand Autoriser les marquages en double est désactivé : le même élément est enregistré au maximum une fois pendant ce nombre de secondes ; minimum 120 secondes",
    sys_bangumi_dup_throttle_invalid:
        "La limitation doit être entre 0 et 2 592 000 secondes (30 jours) ; corrigée automatiquement",

    // TMDB
    sys_tmdb: "Intégration TMDB",
    sys_tmdb_key: "Clé API",
    sys_tmdb_key_desc:
        "Clé API TMDB pour récupérer les métadonnées manquantes du serveur multimédia lors de la synchronisation.",
    sys_tmdb_api_link: "Créer une clé API",
    sys_tmdb_key_placeholder: "",

    // ── Brand refresh (v7) — English fallback ────────────────────────────────
    nav_top_overview: "Accueil",
    nav_top_play: "Play",
    nav_top_sync: "Sync",
    nav_top_logs: "Logs",
    nav_top_prefs: "Prefs",
    sub_player: "Player",
    sub_version_prefer: "Version et sous-titres",
    sub_bangumi: "Bangumi",
    sub_trakt: "Trakt",
    sub_logs_app: "Kiseki Log",
    sub_logs_mpv: "mpv Log",
    sub_prefs_system: "Système",
    sub_prefs_network: "Réseau et téléchargements",
    sub_prefs_config: "Config File",
    topbar_brand_running_tip: "Click to stop the local service ({addr} · up {uptime})",
    topbar_brand_stopped_tip: "Click to start the local service",
    sys_ui_style_kiseki: "Kiseki (default)",
    sys_nav_style: "Topbar Navigation Style",
    sys_nav_style_desc: "Soft capsule or borderless subtle glow",
    sys_nav_style_boxed: "Soft capsule",
    sys_nav_style_flat: "Borderless",
    sys_bg_atmos: "Background Atmosphere",
    sys_bg_atmos_desc: "Clean / faint corner haze / blurred top mist",
    sys_bg_atmos_none: "Clean (default)",
    sys_bg_atmos_corners: "Faint corner haze",
    sys_bg_atmos_mist: "Blurred top mist",
    sys_motion_level: "Motion",
    sys_motion_level_desc:
        "Controls logo transitions, dial rotation, and view animations; follows system reduced motion",
    sys_motion_level_flow10: "Standard",
    sys_motion_level_static: "Reduced (static)",
    sys_pause_dial_on_blur: "Pause dial when unfocused",
    sys_pause_dial_on_blur_desc:
        "Pause the home dial rings while another app has focus to reduce overhead. Turn off to keep spinning when visible (always paused when minimized).",
    sys_topbar_status: "Show port and uptime in the topbar",
    sys_topbar_status_desc:
        "Shows the local address and uptime next to the Kiseki icon; when off they stay in the hover tooltip",
    net_proxy_section: "Proxy",
    net_download_section: "Download & Preload",
    ov_day_today: "Today",
    ov_day_yesterday: "Yesterday",
    ov_recent_sync_partial: "Partial sync",
    ov_target_unmatched: "Unmatched · bind mapping",
    ov_target_search: "Search",
    ov_target_backfill_items: "+{count} backfilled",
    ov_diag_copy: "Copy diagnostic",
    ov_diag_copy_tip: "Copy a sanitized diagnostic snapshot for bug reports",
    ov_diag_copied: "Diagnostic copied",
    ov_diag_copy_failed: "Failed to copy diagnostic",
    ov_empty_stopped_title: "Local service stopped",
    ov_empty_stopped_sub:
        "Click the Kiseki icon in the top-left corner to start the local service again.",
    ov_empty_waiting_title: "Waiting for your trail",
    ov_empty_waiting_sub:
        "Start playing on Emby or Jellyfin in your browser and sync records will quietly gather here.",
    ov_home_facade_records_sub: "Le rideau tombé, cet instant demeure.",
    ov_home_timeline_lift: "Voir Timeline",
    ov_home_curtain_pull: "Afficher le cadran",
    ov_empty_ready_title: "Local bridge ready",
    ov_empty_ready_sub:
        "No sync service is enabled, so Kiseki simply hands browser playback to your local player.",
    ov_empty_ready_cta: "Enable Bangumi / Trakt sync →",
    logs_diag_copy: "Copy recent failure diagnostic",
    logs_diag_copy_tip:
        "Copy the sanitized Markdown snapshot of the latest Bangumi failure",
    logs_diag_copied: "Diagnostic copied",
    logs_diag_none: "No recent failure diagnostic to copy",
    test_connection: "Test connection",
    sys_trakt_connection: "Trakt Connection",
    sys_trakt_connection_desc:
        "Sign in with the built-in Kiseki app in one click — no keys required",
    sys_trakt_credentials: "Trakt Credentials",
    sys_trakt_custom_client_desc: "Currently using the app you registered on Trakt",
    trakt_login: "Sign in to Trakt",
    trakt_login_waiting: "Waiting for browser confirmation…",
    trakt_login_cancel: "Cancel",
    trakt_login_code_hint: "If the code is not filled in: {code} (click to copy)",
    trakt_login_opened: "Activation page opened in your browser — please confirm",
    trakt_login_failed: "Trakt sign-in failed",
    trakt_code_copied: "Code copied",
    trakt_connected: "Connected",
    trakt_connected_user: "Connected · @{username}",
    trakt_reauth: "Sign in again",
    trakt_switch_builtin: "Switch to built-in Kiseki login",
    trakt_switched_builtin: "Switched to the built-in Kiseki login",
    trakt_custom_client_tag: "Custom Client ID",
    trakt_advanced_title: "Advanced: use a custom Trakt API app",
    trakt_advanced_desc:
        "Only needed if you want to use an app you registered on trakt.tv",
    trakt_invalid_client:
        "This Client ID is no longer valid — switch to the built-in Kiseki login in one click.",
    trakt_invalid_client_custom:
        "This Client ID is no longer valid — check the Client ID and Client Secret of your own Trakt app under Advanced.",
    trakt_no_client:
        "This build ships without a Trakt Client ID; enter your own app Client ID here.",
    trakt_attribution: "Kiseki uses Trakt but is not endorsed or certified by Trakt.",
    trakt_status_expired: "The code expired, please sign in again",
    trakt_status_denied: "Authorization was denied in the browser",
    trakt_status_error: "Something went wrong during authorization",

    // Settings polish
    field_show: "Show",
    field_hide: "Hide",
    close_label: "Close",
    tag_expand_more: "+{count} ▾",
    tag_collapse: "Collapse ▴",
    bgm_test_short: "Test",
    bgm_group_sync: "Matching & Sync",
    bgm_group_mapping: "Custom Subject Mapping",
    bgm_group_advanced: "Advanced",
    trakt_not_connected_title: "Trakt account not connected",
    trakt_not_connected_desc: "Sign in to sync your viewing history automatically",

    // Phase 10 visual polish & modernized settings
    sys_accent_color: "Accent Color",
    sys_accent_color_desc:
        "Monochrome ink by default, or pick any tint from the palette for active controls",
    accent_mono: "Monochrome (default)",
    accent_lavender: "Lavender",
    accent_rose: "Rose",
    accent_cobalt: "Cobalt",
    accent_amber: "Amber",
    accent_teal: "Teal",
    accent_coral: "Coral",
    accent_custom: "Custom color",
    sync_host_scope: "Active Servers",
    sync_host_scope_desc:
        "Applies to all Emby / Jellyfin servers by default, or restrict to specific domains",
    sync_host_scope_all: "All servers",
    sync_host_scope_custom: "Specific domains",
    tag_add_duplicate: "Les entrées en double sont ignorées",
    tag_add_invalid: "Saisissez une entrée valide",
    tag_add_failed: "Échec de l'enregistrement — votre saisie est conservée ; réessayez",
    sync_host_scope_wildcard:
        "« . » signifie tous les serveurs et ne peut pas être ajouté ici — choisissez « Tous les serveurs » ci-dessus ou retirez-le",
    trakt_queued:
        "En file d'attente : {action} — s'exécutera dès la modification en cours terminée",
    trakt_queued_cancel: "Annuler la file",
    trakt_queued_dropped: "Action en file annulée : {action}",
    vp_filter_empty: "Not configured",
    vp_filter_edit: "Edit rule",
    unit_eps: "eps",
    unit_eps_one: "ep",
    unit_items: "items",
    unit_items_one: "item",
    unit_files: "files",
    unit_files_one: "file",
    trakt_limit_hint:
        "If Trakt says you hit the connected-apps limit, revoke an old app under Trakt Connected Apps and try again.",
    ov_addr_copied: "Copied {addr}",
    ov_copy_addr_tip: "Click to copy {addr}",
    ov_dial_start_tip: "Click to start the local service",
    ov_dial_stop_tip: "Click to stop the local service",
    ov_node_open_tip: "Open in {server}",
    ov_unmatched_short: "Unmatched",
    ov_search_in_bgm: "Search “{title}” on Bangumi",
    logs_latest: "↓ Latest",

    // Navigation shell, timeline polish & appearance options
    sys_nav_layout: "Disposition de la navigation",
    sys_nav_layout_desc:
        "Utiliser la barre supérieure par défaut ou passer à une barre latérale repliable",
    sys_nav_layout_topbar: "Barre supérieure",
    sys_nav_layout_console: "Barre latérale",
    sys_platform_columns: "Colonnes de plateforme",
    sys_platform_columns_desc:
        "Flux compact en ligne par défaut, ou colonnes fixes alignées par Bangumi / Trakt",
    sys_platform_columns_compact: "Compact",
    sys_platform_columns_equal: "Colonnes égales",
    sys_air_depth: "Profondeur de l'air",
    sys_air_depth_desc: "Reflet supérieur neutre et ambiance inférieure très légère",
    side_collapse: "Replier la barre latérale",
    side_expand: "Déplier la barre latérale",
    ov_day_meta: "{date} · {count} éléments",
    ov_day_meta_one: "{date} · {count} élément",
    ov_day_count: "{count} éléments",
    ov_day_count_one: "{count} élément",
    ov_day_fail_count: "{count} en échec",
    ov_day_fail_jump_tip: "Aller aux échecs du jour",
    ov_today_digest: "Aujourd'hui",
    ov_today_tick_failed: "Échec de la synchronisation",
    ov_recent_sync_extra_items: "Rattrapé {count} éléments",
    ov_recent_sync_extra_items_one: "Rattrapé {count} élément",

    // Settings IA & unified proxy
    sub_prefs_appearance: "Apparence",
    sub_sync_records: "Historique et notifications",
    sub_logs_settings: "Paramètres des journaux",
    pl_playlist: "Liste de lecture",
    app_group_theme: "Thème et couleur",
    app_group_layout: "Navigation et disposition",
    app_group_display: "Affichage et typographie",
    app_group_motion: "Ambiance et animation",
    net_proxy_address: "Adresse du proxy",
    net_proxy_address_desc:
        "S'applique aux requêtes HTTP/HTTPS et à mpv. Accepte http://, https:// ou host:port (http:// par défaut) ; SOCKS5 non pris en charge. Laisser vide pour désactiver",
    net_proxy_err_scheme:
        "Le protocole {scheme}:// n'est pas pris en charge — utilisez http:// ou https://",
    net_proxy_err_invalid:
        "Adresse proxy invalide — saisissez par ex. 127.0.0.1:7890 ou http://127.0.0.1:7890",
    net_proxy_https_notice:
        "https:// établit une connexion TLS vers le serveur proxy lui-même (les proxys locaux utilisent généralement http://), et mpv prend en charge https:// de façon limitée",
    net_proxy_legacy_split_notice:
        "D'anciennes valeurs HTTP/HTTPS séparées sont encore actives ; appuyez sur Entrée ou cliquez sur Unifier et enregistrer",
    net_proxy_unify_save: "Unifier et enregistrer",
    net_proxy_legacy_single_notice:
        "Only one legacy proxy field is set: API requests use it only for that protocol, but mpv already uses it for all media (including HTTP and private-network targets, with no bypass). Press Enter or click Unify & Save to apply it to both HTTP and HTTPS",
    sys_silent_start_disabled_desc:
        "Activez d'abord le démarrage automatique — le démarrage silencieux ne s'applique qu'à la connexion ; le lancement manuel affiche toujours la fenêtre",
};
