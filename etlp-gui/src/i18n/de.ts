import { zhCN } from "./zh-CN";

export const de: typeof zhCN = {
    ...zhCN,
    ov_addr_copy_failed: "Failed to copy local address",
    vp_filter_checking: "Checking…",
    ov_recent_sync: "Letzte Synchronisierungen",
    ov_recent_sync_clear: "Leeren",
    ov_recent_sync_clear_failed: "Failed to clear recent sync history",
    ov_recent_sync_empty: "Keine letzten Synchronisierungen",
    ov_recent_sync_completed: "Gesehen synchronisiert",
    ov_recent_sync_backfill: "Verlaufs-Nachholung",
    ov_recent_sync_already: "Bereits gesehen",
    ov_recent_sync_failed: "Synchronisierungsfehler",
    ov_recent_sync_open_mapping_tip:
        "Bangumi-ID-Zuordnung öffnen, um eine Regel hinzuzufügen",
    ov_recent_sync_search_bangumi: "Auf Bangumi nach {target} suchen",
    ov_recent_sync_open_link_tip: "Link öffnen",
    ov_recent_sync_multi_bgm: "{count} Bangumi-Einträge",
    ov_recent_sync_movie: "Film",
    ov_recent_sync_backfill_eps: "Nachgeholt {range}",
    ov_recent_sync_plus_eps: "Nachgeholt {count} Ep.",
    ov_recent_sync_plus_eps_one: "Nachgeholt {count} Ep.",
    sys_notifications: "Benachrichtigungen",
    sys_sync_notify_mode: "Sync-Ergebnisbenachrichtigungen",
    sys_sync_notify_mode_desc:
        "Legt fest, ob Desktop-Benachrichtigungen für Bangumi-/Trakt-Sync-Ergebnisse angezeigt werden (pro Sitzung zu höchstens einem Popup zusammengefasst)",
    sys_local_playback_history: "Lokaler Wiedergabeverlauf",
    sys_local_playback_history_desc:
        "Abgeschlossene Wiedergaben ohne Sync-Ergebnis im lokalen Verlauf speichern",
    sys_sync_notify_off: "Aus",
    sys_sync_notify_failure_only: "Nur Fehler",
    sys_sync_notify_all: "Alle Ergebnisse",

    // App
    app_name: "Kiseki",

    // Common
    add: "Hinzufügen",
    add_placeholder: "Eingeben und mit Enter hinzufügen",
    open_dir: "Ordner öffnen",
    loading: "Konfiguration wird geladen…",

    // Overview
    page_overview: "Übersicht",
    ov_service: "Lokaler Dienst",
    ov_running: "Läuft",
    ov_stopped: "Gestoppt",
    ov_port: "Port",
    ov_port_desc: "Lokale Lauschadresse",
    ov_uptime: "Laufzeit",
    ov_uptime_desc: "Seit Dienststart",
    ov_address: "Adresse",
    ov_address_desc: "Nur localhost",
    ov_config: "Einstellungen",
    ov_config_file: "Konfigurationsdatei",
    ov_config_file_desc: "Anzeigen oder in einem externen Editor öffnen",
    ov_edit_config: "Konfiguration bearbeiten",
    ov_restart: "Dienst neu starten",
    ov_restart_desc:
        "Dienst stoppen, Ressourcen freigeben und mit der neuesten Konfiguration neu starten",
    ov_about: "Über",
    ov_about_desc: "Versionsinformationen und Open-Source-Danksagungen",
    ov_view: "Anzeigen",
    ov_start: "Starten",
    ov_stop: "Stoppen",

    // Toasts
    toast_started: "Dienst auf Port {port} gestartet",
    toast_stopped: "Dienst gestoppt",
    toast_restarted: "Dienst auf Port {port} neu gestartet",
    toast_start_failed: "Dienst konnte nicht gestartet werden",
    toast_stop_failed: "Dienst konnte nicht gestoppt werden",
    toast_restart_failed: "Dienst konnte nicht neu gestartet werden",
    toast_open_failed: "Öffnen fehlgeschlagen",
    sync_not_configured: "Noch nicht konfiguriert – füllen Sie zuerst die Felder aus",

    // Player
    page_player: "Player",
    pl_type: "Player-Typ",
    pl_type_desc: "Einen lokalen Medienplayer auswählen",
    pl_startup: "Startoptionen",
    pl_fullscreen: "Vollbild",
    pl_fullscreen_desc: "Den Player im Vollbildmodus starten",
    pl_mute: "Stumm starten",
    pl_mute_desc: "Stumm starten (mpv --mute=yes)",
    pl_pretty_title: "Titel verschönern",
    pl_pretty_title_desc: "Den Servernamen dem Fenstertitel des Players voranstellen",
    pl_kill_start: "Beim Start beenden",
    pl_kill_start_desc: "Vorhandene Player-Prozesse beim Start beenden",
    pl_path: "Player-Pfad",
    pl_path_desc:
        "Optional – leer lassen, um den Player aus dem System-PATH zu verwenden",
    pl_browse: "Durchsuchen…",
    pl_path_error: "Pfad nicht gefunden – bitte Eingabe prüfen",
    pl_progress_support:
        "Fortschrittsmeldung: mpv / IINA werden vollständig unterstützt – Live-Aktualisierungen während der Wiedergabe, Zurückschreiben der Wiedergabeposition beim Beenden, Markieren als gesehen, Trakt-/Bangumi-Synchronisierung und Episodenverfolgung. Andere Player schreiben nur die finale Position und synchronisieren beim Beenden, ohne Live-Meldung während der Wiedergabe; VLC spielt die ganze Staffel durchgehend ab, MPC und dandanplay sind auf eine Episode beschränkt, und das Zurücklesen der Position bei PotPlayer funktioniert nur unter Windows",
    pl_playback: "Wiedergabe & Markierung",
    pl_completion_percent: "Schwelle für Gesehen (%)",
    pl_completion_percent_desc:
        "Als gesehen markieren und mit Bangumi / Trakt synchronisieren, sobald der Wiedergabefortschritt diesen Prozentsatz erreicht oder überschreitet; darunter wird die Position zum Fortsetzen gespeichert (Standard 90 %, Bereich 1–100).",
    pl_completion_percent_invalid:
        "Die Schwelle für Gesehen muss zwischen 1 und 100 liegen",
    pl_resume_rewind_sec: "Rücklauf beim Fortsetzen (s)",
    pl_resume_rewind_sec_desc:
        "Sekunden, um die eine unvollständige Fortsetzungsposition zurückgesetzt wird; 0 speichert die genaue Stoppposition (Standard 2, Bereich 0–60).",
    pl_resume_rewind_sec_invalid:
        "Der Rücklauf beim Fortsetzen muss zwischen 0 und 60 Sekunden liegen",
    pl_chapters_priority: "Cloud-Kapitel in mpv einfügen",
    pl_chapters_priority_desc:
        "Steuert, wie Intro-, Abspann- und Kapitelmarkierungen von Emby/Jellyfin in mpv eingefügt werden: eingebettete Kapitel behalten und nur einfügen, wenn keine vorhanden sind (Standard), immer mit Cloud-Kapiteln überschreiben oder deaktivieren.",
    pl_chapters_priority_fallback: "Eingebettete zuerst (Fallback)",
    pl_chapters_priority_override: "Cloud zuerst (überschreiben)",
    pl_chapters_priority_off: "Aus",

    // Version prefer
    page_vp: "Versionseinstellungen",
    vp_priority: "Versionsreihenfolge",
    vp_keywords: "Versions-Tags",
    vp_keywords_desc:
        "Bei mehreren Versionen einer Folge gewinnt die Datei, deren Pfad das früheste Tag in dieser Liste enthält. Beispiel: „TeamX → GroupA → StreamB” – wenn alle drei vorhanden sind, wird TeamX gewählt; sonst GroupA; usw.",
    vp_keywords_placeholder: "z. B. TeamX, GroupA, StreamB",
    vp_playlist: "Auf Wiedergabeliste anwenden",
    vp_playlist_desc: "Versionspriorität beim Erstellen der Wiedergabeliste verwenden",
    vp_subtitle: "Untertiteleinstellung",
    vp_sub_priority: "Untertitelpriorität",
    vp_sub_priority_desc:
        "Schlüsselwörter der Untertitelspuren der Reihe nach abgleichen",
    vp_sub_priority_placeholder: "z. B. Vereinfacht, CHS",
    vp_sub_extract: "Versionsübergreifende Untertitelextraktion",
    vp_sub_extract_desc:
        "Untertitel aus anderen Versionen extrahieren, wenn in der aktuellen keine gefunden werden",
    vp_sub_extract_placeholder: "z. B. CHS, Vereinfacht",
    vp_limits: "Wiedergabelisten-Limits",
    vp_max_eps: "Max. Episoden pro Sitzung",
    vp_max_eps_desc:
        "Episoden werden bei Erreichen dieses Limits abgeschnitten; 0 oder leer bedeutet unbegrenzt (empfohlen: 10–100)",
    vp_filter: "Versions-Fingerabdruck",
    vp_filter_desc:
        "Extrahiert Versionsmerkmale aus dem Pfad der aktuellen Datei als „Fingerabdruck”. Nur Folgen mit exakt derselben Merkmalsmenge werden zur Wiedergabeliste hinzugefügt – so wird die gesamte Staffel auf dieselbe Version fixiert. Beispiel: matcht der Regex „TeamX|1080p” in der aktuellen Datei, werden nur Folgen mit beiden Begriffen aufgenommen (leer lassen zum Deaktivieren)",
    vp_filter_placeholder: "z. B. |TeamX|1080p|CHS",
    vp_filter_valid: "Gültiger Regex",
    vp_filter_invalid: "Ungültiger Regex",

    // Network
    page_network: "Netzwerk",
    net_proxy_http: "HTTP-Proxy",
    net_proxy_https: "HTTPS-Proxy",
    net_proxy_socks5: "SOCKS5-Proxy",
    net_proxy_desc:
        "Nur host:port eingeben; vollständige URL einfügen zur automatischen Erkennung; leer lassen zum Deaktivieren",
    net_proxy_https_desc:
        "Für verschlüsselte (HTTPS)-Verbindungen; fällt auf HTTP-Proxy zurück, wenn leer; gleiches Format wie HTTP",
    net_proxy_socks5_desc:
        "Leitet den gesamten Protokoll-Traffic weiter; ideal für Netzwerke ohne HTTP-Tunnel; leer lassen zum Deaktivieren",
    net_proxy_enabled: "Proxy aktivieren",
    net_proxy_enabled_desc:
        "Wenn deaktiviert, bleibt die URL gespeichert, aber alle Verbindungen sind direkt; private IPs (192.168.x, 10.x) werden automatisch umgangen",
    net_skip_tls: "TLS-Überprüfung überspringen",
    net_skip_tls_desc: "Für selbstsignierte Medienserver – unsicher",
    net_redirect: "Weiterleitungserkennung",
    net_redirect_hosts: "Auf Weiterleitungen zu prüfende Hosts",
    net_redirect_hosts_desc:
        "Stream-URLs dieser Hosts werden vor der Übergabe an den Player auf 30x-Weiterleitungen geprüft (standardmäßig leer)",

    // System
    page_system: "System",
    sys_appearance: "Erscheinungsbild",
    sys_theme: "Design",
    sys_theme_desc: "Hell, dunkel oder dem System folgen",
    sys_lang: "Sprache",
    sys_lang_desc: "Anzeigesprache der Oberfläche",
    sys_theme_system: "System",
    sys_theme_light: "Hell",
    sys_theme_dark: "Dunkel",
    sys_lang_system: "System",
    sys_display: "Anzeige",
    sys_font_size: "Schriftgröße",
    sys_font_size_desc: "Die Textgröße der Oberfläche anpassen",
    sys_zoom: "UI-Skalierung",
    sys_zoom_desc: "HiDPI-/Hochauflösungs-Gesamtzoom – aktueller DPR: {dpr}",
    sys_font: "UI-Schriftart",
    sys_font_desc: "Die Schriftart der Oberfläche auswählen",
    sys_font_default: "Standard (system-ui)",
    sys_startup: "Start",
    sys_autostart: "Bei Anmeldung starten",
    sys_autostart_desc: "Die App nach der Anmeldung automatisch starten",
    sys_silent_start: "Stiller Start",
    sys_silent_start_desc:
        "Nur beim Autostart minimiert im Tray starten; manuelle Starts zeigen weiterhin das Hauptfenster",
    sys_service: "Local Service",
    sys_listen_port: "Listen Port",
    sys_listen_port_desc:
        "Port used by the browser userscript to reach the local service. Changing it restarts the service automatically and must match the userscript port.",
    sys_listen_port_invalid: "Port must be between 1 and 65535; corrected automatically",
    sys_logs_title: "Protokolle",
    sys_log_level: "Protokollstufe",
    sys_log_level_desc: "Für ausführlichere Ausgabe bei der Fehlersuche auf Debug setzen",
    sys_log_max_size: "Max. Protokollgröße (MB)",
    sys_log_max_size_desc:
        "Bei einer neuen Datei rotieren, sobald die aktuelle diese Größe überschreitet (20–200 MB)",
    sys_log_max_size_capped: "Auf das Maximum von 200 MB begrenzt",
    sys_log_max_size_floored: "Auf das Minimum von 20 MB angehoben",
    sys_log_max_files: "Max. Protokolldateien",
    sys_log_max_files_desc:
        "Anzahl der zu behaltenden rotierten Protokolldateien (1–14); die älteste wird entfernt",
    sys_log_max_files_capped: "Auf das Maximum von 14 Dateien begrenzt",
    sys_log_mask: "Sensible Tokens maskieren",
    sys_log_mask_desc: "Sensiblen Text in Protokollen durch Platzhalter ersetzen",
    sys_cache: "Cache",
    sys_cache_size: "Aktuelle Cache-Größe",
    sys_cache_size_desc:
        "Von Protokollen und anderem Laufzeit-Cache belegter Speicherplatz",
    sys_cache_clear: "Cache leeren",
    sys_cache_clear_desc: "Die Protokolldateien leeren, um Speicherplatz freizugeben",
    cache_confirm_title: "Cache leeren",
    cache_confirm_message:
        "Der Dienst muss vor dem Leeren des Caches gestoppt werden, da sonst gerade geschriebene Protokolle inkonsistent werden können. Bestätigen Sie, dass der Dienst gestoppt ist, und fortfahren?",
    cache_confirm_ok: "Leeren",
    cache_confirm_cancel: "Abbrechen",
    cache_stop_first: "Stoppen Sie den Dienst, bevor Sie den Cache leeren",
    cache_cleared: "Cache geleert, {size} freigegeben",
    sys_general: "Allgemein",
    sys_about: "Über",
    sys_about_desc: "Versionsinformationen und Open-Source-Danksagungen",
    sys_download: "Downloads",
    sys_speed_limit: "Geschwindigkeitslimit (MiB/s)",
    sys_speed_limit_desc:
        "Begrenzt die von Downloads und Vorab-Caching genutzte Bandbreite (MiB/s); 0 = unbegrenzt",
    sys_download_note:
        "Vorab-Laden und Download-Modus werden durch die Befehle des Browser-Userscripts ausgelöst, nicht hier umgeschaltet: „Während der Wiedergabe cachen” des Skripts ist Vorab-Laden und „Nur herunterladen” ist der Download-Modus; der Download-Modus erfordert außerdem, dass Ihr Medienserver-Konto Ressourcen-Downloads erlaubt",
    sys_trakt: "Trakt.tv-Scrobbling",
    sys_trakt_sync_note:
        "Wenn die Wiedergabe endet, wird Ihr Sehverlauf automatisch mit Trakt synchronisiert: Ab etwa 80 % wird die Episode als gesehen markiert, darunter bleibt sie unmarkiert; weitere Episoden derselben Staffel, die Sie in Ihrem Medienserver bereits beendet haben, werden ebenfalls markiert, ohne bereits vorhandene zu duplizieren. Unter 80 % wird Ihre Position gemerkt, damit Sie später fortfahren können, und die nächste Episode erscheint unter „Weiter ansehen”; erneutes Ansehen derselben Episode wird wieder aufgezeichnet – ob ein kurzer Zeitabstand zulässig ist, steuert der Schalter „Duplikate zulassen” unten.",
    sys_trakt_enabled: "Trakt-Sync aktivieren",
    sys_trakt_enabled_desc:
        "Wenn deaktiviert, werden keine Wiedergabedaten an Trakt synchronisiert",
    sys_trakt_setup_copy_failed:
        "Kopieren fehlgeschlagen – bitte manuell auswählen und kopieren",
    sys_trakt_id: "Client-ID",
    sys_trakt_id_desc:
        "Optional: leer lassen für die integrierte Kiseki-Anmeldung; nur für eine eigene Trakt-App ausfüllen",
    sys_trakt_id_placeholder: "Optional: Client ID deiner eigenen Trakt-App",
    sys_trakt_secret: "Client-Secret",
    sys_trakt_secret_desc:
        "Optional: nur für eine eigene vertrauliche Trakt-App; leer lassen für die schlüssellose Gerätecode-Anmeldung",
    sys_trakt_secret_placeholder: "Optional: Client Secret deiner eigenen Trakt-App",
    sys_trakt_host: "Host aktivieren",
    sys_trakt_host_desc:
        "Kommagetrennte Host-Schlüsselwörter, leer lassen zum Deaktivieren；z. B. emby.local, 192.168.1",
    sys_trakt_host_placeholder: "z. B. localhost, 192.168., emby.example.com",
    sys_trakt_dup: "Doppeltes Markieren zulassen",
    sys_trakt_dup_desc:
        "Wenn aktiviert, wird bei jedem Abschluss dieselbe Episode/derselbe Film erneut markiert; wenn deaktiviert, gilt eine gedrosselte Duplikatentfernung: dasselbe Element, das innerhalb des unten festgelegten Drosselfensters erneut beendet wird, wird nur einmal markiert (nachgetragene frühere Episoden werden immer dedupliziert)",
    sys_trakt_dup_throttle: "Drosselung für doppeltes Markieren (Sekunden)",
    sys_trakt_dup_throttle_desc:
        "Wirksam, wenn „Doppeltes Markieren zulassen” deaktiviert ist: dasselbe Element, das innerhalb dieser Sekundenzahl erneut beendet wird, wird nur einmal aufgezeichnet. Minimum 120 s",
    sys_trakt_dup_throttle_invalid:
        "Die Drosselung muss zwischen 0 und 2.592.000 Sekunden (30 Tage) liegen; wurde automatisch korrigiert",
    sys_bangumi: "Bangumi.tv-Verfolgung",
    sys_bangumi_sync_note:
        "Wenn die Wiedergabe endet, wird Ihr Sehverlauf automatisch mit Bangumi synchronisiert: Ab ≥ 80 % wird die aktuelle Episode als gesehen markiert, darunter bleibt sie unmarkiert; weitere bereits abgeschlossene Episoden derselben Staffel im Medienserver werden ebenfalls nachgetragen, ohne Duplikate. Wenn nichts zu markieren ist (< 80 % und keine Verlaufseinträge), wird das Werk nur als „schaue gerade” eingetragen, sofern die effektive Wiedergabezeit ≥ 20 Sekunden beträgt – andernfalls wird der Eintrag übersprungen, um Fehlauslöser zu vermeiden.",
    sys_bangumi_enabled: "Bangumi-Sync aktivieren",
    sys_bangumi_enabled_desc:
        "Wenn deaktiviert, werden keine Wiedergabedaten an Bangumi synchronisiert",
    sys_bangumi_host: "Host aktivieren",
    sys_bangumi_host_desc:
        "Kommagetrennte Host-Schlüsselwörter, leer lassen zum Deaktivieren；z. B. emby.local, 192.168.1",
    sys_bangumi_host_placeholder: "z. B. localhost, 192.168., emby.example.com",
    sys_bangumi_user: "Benutzername / UID",
    sys_bangumi_user_desc: "bgm.tv-Benutzername oder die Ziffern in bgm.tv/user/123456",
    sys_bangumi_user_placeholder: "z. B. 123456",
    sys_bangumi_token: "Zugriffstoken",
    sys_bangumi_token_desc:
        "Erzeugt unter next.bgm.tv/demo/access-token – leer lassen zum Deaktivieren",
    sys_bangumi_token_placeholder: "Leer lassen, um Bangumi zu deaktivieren",
    sys_bangumi_private: "Private Sammlung",
    sys_bangumi_private_desc:
        "Neu synchronisierte Einträge in Ihrem öffentlichen Profil verbergen",
    sys_bangumi_genres: "Genre-Filter",
    sys_bangumi_genres_desc:
        "Regex, der mit den Serien-Genres abgeglichen wird; nur passende Serien werden synchronisiert",
    sys_bangumi_genres_placeholder: "动画|anime",
    sys_bangumi_map: "ID-Zuordnung",
    sys_bangumi_map_desc:
        "Eine tmdb-/imdb-/tvdb-Serie oder einen Film an ein genaues Bangumi-Subjekt binden; hat höchste Priorität. Drei Staffelformate: ganze Staffel (S4), geschlossener Episodenbereich (S5E1~S5E50, nur Episoden 1–50), offener Bereich (S5E51++, ab Episode 51). E±N rechts verschiebt den lokalen Episodenindex auf die Bangumi-Sortiernummer. Beispiele: tmdb:10000|type:tv|S4 -> bgm:20000|E+59; tmdb:10000|type:tv|S5E1~S5E50 -> bgm:20001; tmdb:10000|type:tv|S5E51++ -> bgm:20002; tmdb:10001|type:movie -> bgm:30000. Ohne type wird er aus der Staffel abgeleitet (eine Staffel bedeutet TV, sonst Film)",
    map_placeholder: "tmdb:10000|type:tv|S4 -> bgm:20000|E+59",
    map_check: "Prüfen & hinzufügen",
    map_remove: "Entfernen",
    map_copy: "Kopieren",
    map_group_add: "Neue Gruppe",
    map_group_name_placeholder: "Gruppenname",
    map_group_add_confirm: "Erstellen",
    map_group_delete: "Gruppe löschen",
    map_group_delete_confirm: "Gruppe „{name}” und alle zugehörigen Einträge löschen?",
    map_item_delete_title: "Eintrag entfernen",
    map_item_delete_confirm: "Diesen Eintrag entfernen?\n{entry}",
    map_group_default_label: "Standard",
    map_export: "Exportieren",
    map_export_done: "Zuordnungen exportiert",
    map_import: "Importieren",
    map_import_prefer: "Import bevorzugen (lokale Konflikte überschreiben)",
    map_import_done: "Import abgeschlossen: {added} hinzugefügt, {replaced} ersetzt",
    map_import_url: "Von URL importieren",
    map_import_url_placeholder: "https://example.com/bangumi_map.json",
    map_import_url_confirm: "Importieren",
    cfg_backup_busy: "Sicherung läuft…",
    cfg_write_in_progress:
        "Eine andere Einstellungsänderung wird noch gespeichert — bitte gleich erneut versuchen",
    cfg_importing: "Importieren…",
    bgm_auto_mark_subject_watched: "Automatisch als gesehen markieren",
    bgm_auto_mark_subject_watched_desc:
        "Markiert den gesamten Eintrag automatisch als gesehen, wenn alle Hauptepisoden als gesehen markiert sind",
    bgm_history_follow_media_server: "Verlauf folgt Medienserver",
    bgm_history_follow_media_server_desc:
        "Wenn eine Medienserver-Staffel mehreren Bangumi-Sammlungen entspricht, werden auch die früheren vom Server als abgespielt markierten Sammlungen nachgetragen. Bei Aus wird nur die Sammlung der gerade angesehenen Folge nachgetragen.",
    bgm_date_preference: "Erstausstrahlungsdatum für Episodenzuordnung",
    bgm_date_preference_desc:
        "Quelle des Erstausstrahlungsdatums zur genauen Zuordnung von Episoden, wenn sich die Staffeln des Medienservers von den Bangumi-Sammlungen unterscheiden (z. B. geteilte Handlungsbögen, Filme oder lange durchgehende Serien). TMDB korrigiert falsche Episodennummern durch fehlerhafte lokale Metadaten.",
    bgm_date_preference_emby: "Medienserver (Standard)",
    bgm_date_preference_tmdb: "TMDB",
    bgm_mark_watching: "Als Schauend markieren",
    bgm_mark_watching_desc:
        "Ein: Jede Teilansicht markiert das Werk als schauend. Aus: Nur eine vollständig gesehene Episode aktualisiert den Sammlungsstatus.",
    map_err_empty: "Geben Sie eine Zuordnung ein",
    map_err_format: "Fehlerhaft – erwartet „LHS -> RHS”",
    map_err_provider: "Unbekannte Quelle; nur tmdb / imdb / tvdb werden unterstützt",
    map_err_provider_id: "Ungültige ID (tmdb/tvdb numerisch, imdb beginnt mit tt)",
    map_err_type: "type muss tv oder movie sein",
    map_err_season: "Ungültige Staffel; erwartet eine positive Ganzzahl wie S4",
    map_err_ep_range:
        "Ungültiger Episodenbereich; verwende S5E106~S5E157 (geschlossen) oder S5E158++ (offen); Start darf nicht größer als Ende sein",
    map_err_subject: "Ungültige Bangumi-Subjekt-ID; erwartet eine positive Ganzzahl",
    map_err_offset:
        "Ungültiger Episoden-Offset; erwartet eine Ganzzahl wie E+59 oder E-3",
    map_err_movie_season:
        "Ein Film kann keine Staffel oder keinen Episoden-Offset tragen",
    map_err_duplicate: "Eine identische Zuordnung existiert bereits",
    sync_refresh: "Autorisierung aktualisieren",
    sync_refreshing: "Wird aktualisiert…",
    sync_authorize_opened:
        "Autorisierungsseite geöffnet – schließen Sie sie im Browser ab",
    sync_auth_valid: "Autorisierung ist gültig",
    sync_start_service_first: "Starten Sie zuerst den Dienst",
    sync_refresh_confirm_title: "Autorisierung aktualisieren",
    sync_refresh_confirm_message:
        "Autorisierung jetzt manuell aktualisieren? Wenn das aktuelle Token ungültig ist, wird die Autorisierungsseite in Ihrem Browser geöffnet.",
    sync_refresh_confirm_ok: "Aktualisieren",
    sync_test: "Autorisierung prüfen",
    sync_test_desc: "Prüfen, ob die aktuellen Anmeldedaten funktionieren",
    sync_testing: "Wird geprüft…",
    sync_test_ok: "Autorisierung funktioniert",
    sync_test_fail:
        "Autorisierung fehlgeschlagen – die Konfiguration ist möglicherweise falsch oder noch nicht autorisiert. Klicken Sie oben rechts auf „Autorisierung aktualisieren”.",
    sync_incomplete:
        "Konfiguration unvollständig – füllen Sie die Pflichtfelder vor der Prüfung aus",

    // Config tab (config file + backup / restore / reset / update)
    page_config: "Konfiguration",
    cfg_file_title: "Konfigurationsdatei",
    cfg_backup_title: "Sichern & Wiederherstellen",
    cfg_backup_now: "Jetzt sichern",
    cfg_backup_now_desc:
        "Die aktuelle Konfiguration in ein ZIP-Backup mit Zeitstempel packen",
    cfg_backup_done: "Konfiguration gesichert",
    cfg_backup_list: "Backups",
    cfg_backup_list_desc: "Es werden bis zu 5 Backups aufbewahrt – aktuell {count}",
    cfg_backup_empty: "Noch keine Backups",
    cfg_view: "Anzeigen",
    cfg_restore: "Wiederherstellen",
    cfg_delete: "Löschen",
    cfg_import: "Backup importieren",
    cfg_import_desc:
        "Konfiguration aus einer externen ZIP-Datei importieren und wiederherstellen",
    cfg_restore_done: "Konfiguration wiederhergestellt",
    cfg_restore_confirm_title: "Konfiguration wiederherstellen",
    cfg_restore_confirm_message:
        "Aktuelle Konfiguration mit Backup „{name}” überschreiben? Dies kann nicht rückgängig gemacht werden.",
    cfg_restore_progress_title: "Konfiguration wird wiederhergestellt",
    cfg_restore_progress_message:
        "Die Konfiguration wird geschrieben und auf den lokalen Dienst angewendet. Lassen Sie die App geöffnet, bis dies abgeschlossen ist.",
    cfg_restore_progress_label: "Konfiguration wird angewendet {progress}%",
    cfg_restore_progress_waiting: "Anwendung der Konfiguration wird abgeschlossen…",
    cfg_restore_failed_title: "Wiederherstellung fehlgeschlagen",
    cfg_restore_error_ack: "OK",
    cfg_restore_error_read:
        "Die Sicherungsdatei konnte nicht gelesen werden. Prüfen Sie, ob sie noch vorhanden und zugänglich ist.",
    cfg_restore_error_zip:
        "Die Sicherungsdatei konnte nicht verarbeitet werden. Wählen Sie eine gültige ZIP-Sicherung der Konfiguration.",
    cfg_restore_error_missing_config:
        "Der Sicherung fehlt der Konfigurationsinhalt. Wählen Sie die richtige Sicherungsdatei.",
    cfg_restore_error_invalid_config:
        "Das Format der gesicherten Konfiguration ist ungültig. Ihre aktuelle Konfiguration wurde nicht überschrieben.",
    cfg_restore_error_write:
        "Die Konfiguration konnte nicht geschrieben werden. Prüfen Sie Speicherplatz und Dateiberechtigungen und versuchen Sie es erneut.",
    cfg_restore_error_apply:
        "Die Konfiguration wurde geschrieben, konnte aber nicht auf den lokalen Dienst angewendet werden. Starten Sie die App neu und prüfen Sie die Konfiguration.",
    cfg_restore_error_internal:
        "Die Wiederherstellung wurde unerwartet beendet. Starten Sie die App neu und versuchen Sie es erneut.",
    cfg_restore_error_generic:
        "Die Konfiguration konnte nicht wiederhergestellt werden. Versuchen Sie es später erneut.",
    cfg_import_confirm_title: "Konfiguration importieren & wiederherstellen",
    cfg_import_confirm_message:
        "Dieses Backup importieren und die aktuelle Konfiguration überschreiben? Dies kann nicht rückgängig gemacht werden.",
    cfg_delete_confirm_title: "Backup löschen",
    cfg_delete_confirm_message: "Backup „{name}” löschen?",
    cfg_reset_title: "Zurücksetzen",
    cfg_reset: "Auf Standard zurücksetzen",
    cfg_reset_desc: "Alle Einstellungen auf ihre Standardwerte zurücksetzen",
    cfg_reset_done: "Konfiguration auf Standard zurückgesetzt",
    cfg_reset_confirm_title: "Konfiguration zurücksetzen",
    cfg_reset_confirm_message:
        "Auf die Standardkonfiguration zurücksetzen? Die aktuelle Konfiguration wird überschrieben – dies kann nicht rückgängig gemacht werden.",
    cfg_update_title: "Aktualisierung",
    cfg_update_auto: "Automatisch nach Updates suchen",
    cfg_update_auto_desc:
        "Beim Start GitHub auf neue Releases prüfen und einen Hinweis in der Übersicht anzeigen",
    cfg_update_channel: "Update-Kanal",
    cfg_update_channel_desc:
        "Stable folgt den Upstream-Releases; Nightly folgt Entwicklungs-Builds und weist weiterhin auf neuere stabile Upstream-Releases hin",
    cfg_update_channel_stable: "Stable",
    cfg_update_channel_nightly: "Nightly",
    cfg_update_check: "Jetzt prüfen",
    cfg_update_check_desc: "Jetzt GitHub auf eine neuere Version prüfen",
    cfg_update_checking: "Wird geprüft…",
    cfg_update_check_failed:
        "Die Suche nach Updates ist fehlgeschlagen. Bitte versuchen Sie es später erneut.",
    cfg_update_available: "Neue Version v{version} gefunden",
    cfg_update_latest: "Sie verwenden die neueste Version v{version}",
    cfg_update_current_ver: "Aktuelle Version",
    cfg_update_latest_ver: "Neueste Version",
    cfg_update_up_to_date: "Aktuell",
    cfg_update_install: "Herunterladen & Installieren",

    // Update banner (overview)
    ov_update_available: "Neue Version v{version} verfügbar",
    ov_update_action: "Update installieren",
    ov_update_dismiss: "Diese Version ignorieren",
    ov_update_downloading: "Update wird heruntergeladen…",
    ov_update_failed: "Update fehlgeschlagen",
    ov_update_rate_limited:
        "GitHub-Anfragelimit erreicht. Bitte später erneut versuchen oder den Netzwerkknoten wechseln.",
    ov_update_checksum_mismatch:
        "Prüfsummenprüfung des Update-Pakets fehlgeschlagen (SHA-256 stimmt nicht überein). Installation abgebrochen; bitte erneut versuchen.",
    ov_update_extracting: "Update wird entpackt…",
    ov_update_installing: "Neue Version wird installiert…",
    ov_update_completed: "Auf {version} aktualisiert",
    ov_update_in_progress: "Update läuft bereits",
    sys_privacy: "Datenschutz",
    sys_no_progress: "Echtzeit-Fortschrittsmeldung deaktivieren",
    sys_no_progress_desc:
        "Während der Wiedergabe keine Fortschritts-Heartbeats an Emby/Jellyfin; beim Beenden wird der endgültige Stand unterhalb der Abschlussschwelle gemeldet, andernfalls der Eintrag als gesehen markiert",
    sys_brand_logo: "Markenbereich anzeigen",
    sys_brand_logo_desc:
        "Blendet den Markennamen neben dem Kiseki-Symbol in der oberen Leiste aus; das Symbol selbst bleibt der Schalter für den lokalen Dienst",
    sys_brand_name: "Markenname",
    sys_brand_name_desc:
        "Leer lassen, um automatisch den integrierten lokalisierten Markennamen zu verwenden",
    sys_app_icon: "Benutzerdefiniertes Symbol",
    sys_app_icon_desc:
        "PNG-Bild für das Markenbild im Fenster wählen; Mindestauflösung 512x512",
    sys_app_icon_choose: "Bild wählen",
    sys_app_icon_reset: "Zurücksetzen",
    sys_app_icon_saved: "Symbol aktualisiert",
    sys_app_icon_reset_done: "Standardsymbol wiederhergestellt",
    sys_app_icon_too_small:
        "Bildauflösung ist zu niedrig ({size}); mindestens 512x512 erforderlich",
    sys_app_icon_invalid: "Bitte ein gültiges PNG-Bild wählen",
    sys_ui_style: "Visueller Stil",
    sys_ui_style_desc: "Kiseki-Markenstil (alle 12 alten Paletten bleiben verfügbar)",
    sys_ui_style_classic: "Obsidian",
    sys_ui_style_charcoal: "Charcoal",
    sys_ui_style_slate: "Slate",
    sys_live_backdrop: "Live-Hintergrundunschärfe",
    sys_live_backdrop_desc:
        "Aus verwendet ein statisches Material für stabiles Scrollen; ein verwischt den Inhalt hinter dem Fenster wirklich und benötigt mehr Leistung",
    sys_material_blur: "Hintergrundunschärfe",
    sys_material_blur_desc:
        "Passt den Unschärferadius des Materials an; höhere Werte verwischen den Inhalt darunter stärker",
    sys_center_nav: "Seitenleiste zentrieren",
    sys_center_nav_desc: "Die Tabs der Seitenleiste als Gruppe vertikal zentrieren",

    // Log levels
    log_error: "Error – nur Abstürze",
    log_warn: "Warn – ungewöhnliche Zustände",
    log_info: "Info – Standard, alltäglicher Betrieb",
    log_debug: "Debug – Fehlersuche",
    log_trace: "Trace – volle Details",

    // Logs page
    page_logs: "Protokolle",
    logs_app: "App-Protokoll",
    logs_mpv: "mpv-Protokoll",
    logs_filter: "Filtern…",
    logs_clear: "Leeren",
    logs_clear_confirm: "Wirklich leeren?",
    logs_clearing: "Wird geleert…",
    logs_clear_failed: "Protokoll konnte nicht geleert werden",
    logs_clear_failed_detail:
        "Protokoll konnte nicht geleert werden: {kind}, Phase: {stage}, Pfad: {path}",
    logs_bottom: "↓ Nach unten",
    logs_empty: "Warte auf Protokollausgabe…",
    logs_no_mpv:
        "Kein mpv-Protokoll gefunden – klicken Sie auf „mpv-Protokoll wählen”, um eines zu laden",
    logs_lines: "Zeilen",
    logs_lines_one: "Zeile",
    logs_loading_older: "Ältere Protokolle werden geladen…",
    logs_scroll_older: "Nach oben scrollen, um ältere Protokolle zu laden",
    logs_open_folder: "Protokollordner öffnen",
    logs_pick_mpv: "mpv-Protokoll wählen",
    logs_reset_mpv: "Auf Standard zurücksetzen",
    logs_reset_mpv_title: "Zurück zum Standard-mpv-Protokoll im Protokollordner wechseln",
    logs_anon: "Anonym",
    logs_anon_title:
        "Geräte-ID, Tokens, IPs, Benutzer-ID, URL-Host und Bangumi-/Trakt-Benutzernamen nur in der Ansicht ausblenden, praktisch zum Teilen von Screenshots; die Protokolldatei bleibt unverändert – die Dateischwärzung folgt weiterhin dem Schalter „Sensibler Text”",

    // About modal
    about_thanks: "Danksagungen",
    about_thanks_desc: "für endlose Inspiration",
    about_version_label: "Version",

    // Autostart toasts
    autostart_on: "Start bei Anmeldung aktiviert",
    autostart_off: "Start bei Anmeldung deaktiviert",

    // Font size options
    font_12: "12px (kompakt)",
    font_13: "13px (Standard)",
    font_14: "14px (komfortabel)",
    font_15: "15px (groß)",
    font_16: "16px (sehr groß)",

    // Download
    page_download: "Downloads",
    dl_folder: "Download-Ordner",
    dl_folder_desc: "Leer lassen für Systemstandard",
    dl_browse: "Durchsuchen…",
    dl_placeholder: "",
    dl_path_error: "Pfad existiert nicht, bitte Eingabe prüfen",

    // Bangumi duplicate throttle
    sys_bangumi_dup: "Doppelte Markierungen erlauben",
    sys_bangumi_dup_desc:
        "Wenn aktiviert, wird dieselbe Episode/Film jedes Mal neu markiert; wenn deaktiviert, wird Drosselungs-Deduplizierung aktiv: derselbe Eintrag wird nur einmal innerhalb des Drosselungsfensters markiert",
    sys_bangumi_dup_throttle: "Drosselungszeit für Doppelmarkierungen (Sekunden)",
    sys_bangumi_dup_throttle_desc:
        "Aktiv wenn Doppelte Markierungen deaktiviert ist: derselbe Eintrag wird höchstens einmal innerhalb dieser Sekunden aufgezeichnet; mindestens 120 Sekunden",
    sys_bangumi_dup_throttle_invalid:
        "Die Drosselung muss zwischen 0 und 2.592.000 Sekunden (30 Tage) liegen; wurde automatisch korrigiert",

    // TMDB
    sys_tmdb: "TMDB-Integration",
    sys_tmdb_key: "API-Schlüssel",
    sys_tmdb_key_desc:
        "TMDB-API-Schlüssel zum Abrufen von Metadaten, die dem Medienserver bei der Synchronisierung fehlen.",
    sys_tmdb_api_link: "API-Schlüssel erstellen",
    sys_tmdb_key_placeholder: "",

    // ── Brand refresh (v7) — English fallback ────────────────────────────────
    nav_top_overview: "Start",
    nav_top_play: "Play",
    nav_top_sync: "Sync",
    nav_top_logs: "Logs",
    nav_top_prefs: "Prefs",
    sub_player: "Player",
    sub_version_prefer: "Version & Untertitel",
    sub_bangumi: "Bangumi",
    sub_trakt: "Trakt",
    sub_logs_app: "Kiseki Log",
    sub_logs_mpv: "mpv Log",
    sub_prefs_system: "System",
    sub_prefs_network: "Netzwerk & Downloads",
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
    ov_home_facade_records_sub: "Nach dem Vorhang bleibt dieser Augenblick.",
    ov_home_timeline_lift: "Timeline ansehen",
    ov_home_curtain_pull: "Zifferblatt zeigen",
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
    tag_add_duplicate: "Doppelte Einträge werden übersprungen",
    tag_add_invalid: "Bitte einen gültigen Eintrag eingeben",
    tag_add_failed:
        "Speichern fehlgeschlagen — Ihre Eingabe bleibt erhalten; bitte erneut versuchen",
    sync_host_scope_wildcard:
        "„.“ bedeutet alle Server und kann hier nicht hinzugefügt werden – oben „Alle Server“ wählen oder entfernen",
    trakt_queued:
        "In Warteschlange: {action} – wird ausgeführt, sobald die aktuelle Änderung fertig ist",
    trakt_queued_cancel: "Warteschlange abbrechen",
    trakt_queued_dropped: "Eingereihte Aktion abgebrochen: {action}",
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
    sys_nav_layout: "Navigationslayout",
    sys_nav_layout_desc:
        "Standardmäßig die obere Leiste verwenden oder zur einklappbaren Seitenleiste wechseln",
    sys_nav_layout_topbar: "Obere Leiste",
    sys_nav_layout_console: "Seitenleiste",
    sys_platform_columns: "Plattformspalten",
    sys_platform_columns_desc:
        "Standardmäßig kompakter Fluss inline oder feste Spalten, ausgerichtet nach Bangumi / Trakt",
    sys_platform_columns_compact: "Kompakt",
    sys_platform_columns_equal: "Gleiche Spalten",
    sys_air_depth: "Lufttiefe",
    sys_air_depth_desc: "Neutrale Aufhellung oben und dezente Atmosphäre unten",
    side_collapse: "Seitenleiste einklappen",
    side_expand: "Seitenleiste ausklappen",
    ov_day_meta: "{date} · {count} Einträge",
    ov_day_meta_one: "{date} · {count} Eintrag",
    ov_day_count: "{count} Einträge",
    ov_day_count_one: "{count} Eintrag",
    ov_day_fail_count: "{count} fehlgeschlagen",
    ov_day_fail_jump_tip: "Zu den heutigen fehlgeschlagenen Einträgen springen",
    ov_today_digest: "Heute",
    ov_today_tick_failed: "Synchronisierung fehlgeschlagen",
    ov_recent_sync_extra_items: "Nachgeholt {count} Einträge",
    ov_recent_sync_extra_items_one: "Nachgeholt {count} Eintrag",

    // Settings IA & unified proxy
    sub_prefs_appearance: "Erscheinungsbild",
    sub_sync_records: "Verlauf & Benachrichtigungen",
    sub_logs_settings: "Protokolleinstellungen",
    pl_playlist: "Wiedergabeliste",
    app_group_theme: "Design & Farbe",
    app_group_layout: "Navigation & Layout",
    app_group_display: "Anzeige & Typografie",
    app_group_motion: "Atmosphäre & Bewegung",
    net_proxy_address: "Proxy-Adresse",
    net_proxy_address_desc:
        "Gilt für HTTP/HTTPS-Anfragen und mpv. Akzeptiert http://, https:// oder host:port (Standard http://); SOCKS5 wird nicht unterstützt. Leer lassen zum Deaktivieren",
    net_proxy_err_scheme:
        "Proxy-Protokoll {scheme}:// wird nicht unterstützt — bitte http:// oder https:// verwenden",
    net_proxy_err_invalid:
        "Ungültige Proxy-Adresse — z. B. 127.0.0.1:7890 oder http://127.0.0.1:7890",
    net_proxy_https_notice:
        "https:// nutzt TLS zum Proxy-Server selbst (lokale Proxys nutzen meist http://), und mpv unterstützt https://-Proxys nur eingeschränkt",
    net_proxy_legacy_split_notice:
        "Ältere getrennte HTTP/HTTPS-Proxy-Einträge sind noch aktiv; Enter drücken oder Einheitlich speichern klicken",
    net_proxy_unify_save: "Einheitlich speichern",
    net_proxy_legacy_single_notice:
        "Only one legacy proxy field is set: API requests use it only for that protocol, but mpv already uses it for all media (including HTTP and private-network targets, with no bypass). Press Enter or click Unify & Save to apply it to both HTTP and HTTPS",
    sys_silent_start_disabled_desc:
        "Zuerst Autostart aktivieren — stiller Start gilt nur beim Login-Autostart; manuelle Starts zeigen immer das Hauptfenster",
};
