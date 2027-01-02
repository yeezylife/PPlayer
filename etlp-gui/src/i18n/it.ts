import { zhCN } from "./zh-CN";

export const it: typeof zhCN = {
    ...zhCN,
    ov_addr_copy_failed: "Failed to copy local address",
    vp_filter_checking: "Checking…",
    ov_recent_sync: "Sincronizzazione recente",
    ov_recent_sync_clear: "Cancella",
    ov_recent_sync_clear_failed: "Failed to clear recent sync history",
    ov_recent_sync_empty: "Nessuna attività di sincronizzazione recente",
    ov_recent_sync_completed: "Sincronizzazione completata",
    ov_recent_sync_backfill: "Recupero cronologia",
    ov_recent_sync_already: "Già visto",
    ov_recent_sync_failed: "Errore di sincronizzazione",
    ov_recent_sync_open_mapping_tip:
        "Apri la mappatura ID di Bangumi per aggiungere una regola",
    ov_recent_sync_search_bangumi: "Cerca {target} su Bangumi",
    ov_recent_sync_open_link_tip: "Apri link",
    ov_recent_sync_multi_bgm: "{count} schede Bangumi",
    ov_recent_sync_movie: "Film",
    ov_recent_sync_backfill_eps: "Recuperati {range}",
    ov_recent_sync_plus_eps: "Recuperati {count} ep.",
    ov_recent_sync_plus_eps_one: "Recuperato {count} ep.",
    sys_notifications: "Notifiche",
    sys_sync_notify_mode: "Notifiche dei risultati di sincronizzazione",
    sys_sync_notify_mode_desc:
        "Controlla se mostrare notifiche desktop per i risultati di sincronizzazione Bangumi / Trakt (aggregati in al massimo un popup per sessione)",
    sys_local_playback_history: "Cronologia di riproduzione locale",
    sys_local_playback_history_desc:
        "Salva la riproduzione completata senza risultati di sincronizzazione nella cronologia locale",
    sys_sync_notify_off: "Spento",
    sys_sync_notify_failure_only: "Solo errori",
    sys_sync_notify_all: "Tutti i risultati",

    // App
    app_name: "Kiseki",

    // Common
    add: "Aggiungi",
    add_placeholder: "Digita e premi Invio per aggiungere",
    open_dir: "Apri cartella",
    loading: "Caricamento configurazione…",

    // Overview
    page_overview: "Panoramica",
    ov_service: "Servizio locale",
    ov_running: "In esecuzione",
    ov_stopped: "Arrestato",
    ov_port: "Porta",
    ov_port_desc: "Indirizzo di ascolto locale",
    ov_uptime: "Tempo di attività",
    ov_uptime_desc: "Dall'avvio del servizio",
    ov_address: "Indirizzo",
    ov_address_desc: "Solo localhost",
    ov_config: "Impostazioni",
    ov_config_file: "File di configurazione",
    ov_config_file_desc: "Visualizza o apri in un editor esterno",
    ov_edit_config: "Modifica configurazione",
    ov_restart: "Riavvia servizio",
    ov_restart_desc:
        "Arresta il servizio, libera le risorse e riavvia con la configurazione più recente",
    ov_about: "Informazioni",
    ov_about_desc: "Informazioni sulla versione e crediti open source",
    ov_view: "Visualizza",
    ov_start: "Avvia",
    ov_stop: "Arresta",

    // Toasts
    toast_started: "Servizio avviato sulla porta {port}",
    toast_stopped: "Servizio arrestato",
    toast_restarted: "Servizio riavviato sulla porta {port}",
    toast_start_failed: "Impossibile avviare il servizio",
    toast_stop_failed: "Impossibile arrestare il servizio",
    toast_restart_failed: "Impossibile riavviare il servizio",
    toast_open_failed: "Apertura non riuscita",
    sync_not_configured: "Non ancora configurato — compila prima i campi",

    // Player
    page_player: "Lettore",
    pl_type: "Tipo di lettore",
    pl_type_desc: "Scegli un lettore multimediale locale",
    pl_startup: "Opzioni di avvio",
    pl_fullscreen: "Schermo intero",
    pl_fullscreen_desc: "Avvia il lettore in modalità schermo intero",
    pl_mute: "Avvia muto",
    pl_mute_desc: "Avvia in modalità muto (mpv --mute=yes)",
    pl_pretty_title: "Titolo elegante",
    pl_pretty_title_desc:
        "Anteponi il nome del server al titolo della finestra del lettore",
    pl_kill_start: "Termina all'avvio",
    pl_kill_start_desc: "Termina i processi del lettore esistenti all'avvio",
    pl_path: "Percorso del lettore",
    pl_path_desc: "Facoltativo — lascia vuoto per usare il lettore dal PATH di sistema",
    pl_browse: "Sfoglia…",
    pl_path_error: "Percorso non trovato — controlla l'inserimento",
    pl_progress_support:
        "Segnalazione progresso: mpv / IINA sono pienamente supportati — aggiornamenti in tempo reale durante la riproduzione, posizione di ripresa riscritta all'uscita, contrassegno come visto, sincronizzazione Trakt / Bangumi e tracciamento per episodio. Gli altri lettori scrivono solo la posizione finale e sincronizzano all'uscita, senza segnalazione in tempo reale durante la riproduzione; VLC riproduce l'intera stagione di seguito, MPC e dandanplay sono a singolo episodio e la rilettura della posizione di PotPlayer è solo per Windows",
    pl_playback: "Riproduzione e contrassegno",
    pl_completion_percent: "Soglia di completamento (%)",
    pl_completion_percent_desc:
        "Segna come visto e sincronizza con Bangumi / Trakt quando l'avanzamento raggiunge o supera questa percentuale; al di sotto, la posizione viene salvata per la ripresa (predefinito 90%, intervallo 1–100).",
    pl_completion_percent_invalid: "La soglia di completamento deve essere tra 1 e 100",
    pl_resume_rewind_sec: "Riavvolgimento alla ripresa (s)",
    pl_resume_rewind_sec_desc:
        "Secondi sottratti quando si salva una posizione di ripresa incompleta; 0 salva la posizione esatta di arresto (predefinito 2, intervallo 0–60).",
    pl_resume_rewind_sec_invalid:
        "Il riavvolgimento alla ripresa deve essere tra 0 e 60 secondi",
    pl_chapters_priority: "Iniezione capitoli cloud (mpv)",
    pl_chapters_priority_desc:
        "Controlla come i marcatori di sigla, crediti e capitoli di Emby/Jellyfin vengono iniettati in mpv: mantenere i capitoli incorporati e iniettare solo se non ce ne sono (predefinito), sovrascrivere sempre con i capitoli cloud oppure disattivare.",
    pl_chapters_priority_fallback: "Incorporati prima (fallback)",
    pl_chapters_priority_override: "Cloud prima (sovrascrivi)",
    pl_chapters_priority_off: "Disattivato",

    // Version prefer
    page_vp: "Preferenze versione",
    vp_priority: "Ordine di priorità versioni",
    vp_keywords: "Etichette versione",
    vp_keywords_desc:
        "Se esistono più file per lo stesso episodio, vince quello il cui percorso corrisponde all'etichetta più in alto della lista. Esempio: «TeamX → GroupA → StreamB» — se tutte e tre le versioni esistono, si sceglie TeamX; altrimenti GroupA; e così via",
    vp_keywords_placeholder: "es. TeamX, GroupA, StreamB",
    vp_playlist: "Applica alla playlist",
    vp_playlist_desc: "Usa la priorità di versione durante la creazione della playlist",
    vp_subtitle: "Preferenze sottotitoli",
    vp_sub_priority: "Priorità sottotitoli",
    vp_sub_priority_desc:
        "Abbina le parole chiave delle tracce dei sottotitoli in ordine",
    vp_sub_priority_placeholder: "es. Semplificato, CHS",
    vp_sub_extract: "Estrazione sottotitoli tra versioni",
    vp_sub_extract_desc:
        "Estrai i sottotitoli da altre versioni quando non ne vengono trovati nella corrente",
    vp_sub_extract_placeholder: "es. CHS, Semplificato",
    vp_limits: "Limiti playlist",
    vp_max_eps: "Episodi massimi per sessione",
    vp_max_eps_desc:
        "Gli episodi vengono troncati al raggiungimento di questo limite; 0 o vuoto significa illimitato (consigliato: 10–100)",
    vp_filter: "Impronta digitale versione",
    vp_filter_desc:
        "Estrae caratteristiche di versione dal percorso del file in riproduzione come «impronta digitale». Solo gli episodi i cui percorsi corrispondono esattamente allo stesso insieme di caratteristiche vengono aggiunti alla playlist, bloccando l'intera stagione alla stessa versione. Esempio: se il regex corrisponde a «TeamX» e «1080p» nel file attuale, vengono inclusi solo gli episodi che contengono entrambe le parole (vuoto = disabilitato)",
    vp_filter_placeholder: "es. |TeamX|1080p|CHS",
    vp_filter_valid: "Regex valida",
    vp_filter_invalid: "Regex non valida",

    // Network
    page_network: "Rete",
    net_proxy_http: "Proxy HTTP",
    net_proxy_https: "Proxy HTTPS",
    net_proxy_socks5: "Proxy SOCKS5",
    net_proxy_desc:
        "Solo host:port; incolla un URL completo per rilevare lo schema automaticamente; vuoto per disattivare",
    net_proxy_https_desc:
        "Usato per connessioni crittografate (HTTPS); se vuoto, ricade sul proxy HTTP; stesso formato di HTTP",
    net_proxy_socks5_desc:
        "Instrada tutto il traffico di protocolli; ideale per reti senza tunnel HTTP; lasciare vuoto per disabilitare",
    net_proxy_enabled: "Abilita proxy",
    net_proxy_enabled_desc:
        "Se disabilitato, l'URL viene mantenuto ma tutte le connessioni sono dirette; gli IP privati (192.168.x, 10.x ecc.) vengono bypassati automaticamente",
    net_skip_tls: "Salta verifica TLS",
    net_skip_tls_desc: "Per server multimediali autofirmati — non sicuro",
    net_redirect: "Rilevamento reindirizzamenti",
    net_redirect_hosts: "Host da sondare per i reindirizzamenti",
    net_redirect_hosts_desc:
        "Gli URL di streaming di questi host vengono sondati per reindirizzamenti 30x prima di passarli al lettore (vuoto per impostazione predefinita)",

    // System
    page_system: "Sistema",
    sys_appearance: "Aspetto",
    sys_theme: "Tema",
    sys_theme_desc: "Chiaro, scuro o segui il sistema",
    sys_lang: "Lingua",
    sys_lang_desc: "Lingua di visualizzazione dell'interfaccia",
    sys_theme_system: "Sistema",
    sys_theme_light: "Chiaro",
    sys_theme_dark: "Scuro",
    sys_lang_system: "Sistema",
    sys_display: "Schermo",
    sys_font_size: "Dimensione carattere",
    sys_font_size_desc: "Regola la dimensione del testo dell'interfaccia",
    sys_zoom: "Scala interfaccia",
    sys_zoom_desc: "Zoom complessivo HiDPI / alta risoluzione — DPR attuale: {dpr}",
    sys_font: "Carattere interfaccia",
    sys_font_desc: "Scegli il carattere dell'interfaccia",
    sys_font_default: "Predefinito (system-ui)",
    sys_startup: "Avvio",
    sys_autostart: "Avvia all'accesso",
    sys_autostart_desc: "Avvia automaticamente l'app dopo l'accesso",
    sys_silent_start: "Avvio silenzioso",
    sys_silent_start_desc:
        "Avvia nascosto nell'area di notifica all'accesso; l'avvio manuale mostra sempre la finestra principale",
    sys_service: "Local Service",
    sys_listen_port: "Listen Port",
    sys_listen_port_desc:
        "Port used by the browser userscript to reach the local service. Changing it restarts the service automatically and must match the userscript port.",
    sys_listen_port_invalid: "Port must be between 1 and 65535; corrected automatically",
    sys_logs_title: "Log",
    sys_log_level: "Livello di log",
    sys_log_level_desc:
        "Imposta su Debug per un output più dettagliato durante la risoluzione dei problemi",
    sys_log_max_size: "Dimensione massima log (MB)",
    sys_log_max_size_desc:
        "Ruota verso un nuovo file quando quello corrente supera questa dimensione (20–200 MB)",
    sys_log_max_size_capped: "Limitato al massimo di 200 MB",
    sys_log_max_size_floored: "Aumentato al minimo di 20 MB",
    sys_log_max_files: "Numero massimo di file di log",
    sys_log_max_files_desc:
        "Numero di file di log ruotati da conservare (1–14); il più vecchio viene rimosso",
    sys_log_max_files_capped: "Limitato al massimo di 14 file",
    sys_log_mask: "Maschera token sensibili",
    sys_log_mask_desc: "Sostituisci il testo sensibile nei log con segnaposto",
    sys_cache: "Cache",
    sys_cache_size: "Dimensione cache attuale",
    sys_cache_size_desc: "Spazio su disco usato dai log e da altra cache di runtime",
    sys_cache_clear: "Svuota cache",
    sys_cache_clear_desc: "Svuota i file di log per liberare spazio su disco",
    cache_confirm_title: "Svuota cache",
    cache_confirm_message:
        "Il servizio deve essere arrestato prima di svuotare la cache, altrimenti i log in fase di scrittura potrebbero risultare incoerenti. Confermi che il servizio è arrestato e procedi?",
    cache_confirm_ok: "Svuota",
    cache_confirm_cancel: "Annulla",
    cache_stop_first: "Arresta il servizio prima di svuotare la cache",
    cache_cleared: "Cache svuotata, liberati {size}",
    sys_general: "Generale",
    sys_about: "Informazioni",
    sys_about_desc: "Informazioni sulla versione e crediti open source",
    sys_download: "Download",
    sys_speed_limit: "Limite di velocità (MiB/s)",
    sys_speed_limit_desc:
        "Limita la banda usata da download e precaricamento (MiB/s); 0 = illimitato",
    sys_download_note:
        "Il precaricamento e la modalità download sono attivati dai comandi dello userscript del browser, non commutati qui: «cache durante la riproduzione» dello script è il precaricamento e «solo download» è la modalità download; la modalità download richiede inoltre che l'account del tuo media server consenta i download delle risorse",
    sys_trakt: "Scrobbling Trakt.tv",
    sys_trakt_sync_note:
        "Al termine della riproduzione, la tua visione viene sincronizzata automaticamente con Trakt: raggiungendo circa l'80% o più l'episodio viene contrassegnato come visto, al di sotto resta non contrassegnato; vengono contrassegnati anche gli altri episodi della stessa stagione già completati nel tuo media server, senza duplicare quelli già presenti. Sotto l'80% la tua posizione viene memorizzata per riprendere più tardi e l'episodio successivo appare in «Continua a guardare»; riguardare lo stesso episodio lo registra di nuovo — se sia consentito un breve intervallo è controllato dall'interruttore «consenti duplicati» qui sotto.",
    sys_trakt_enabled: "Abilita sincronizzazione Trakt",
    sys_trakt_enabled_desc:
        "Se disattivato, nessun dato di visione viene sincronizzato con Trakt",
    sys_trakt_setup_copy_failed: "Copia non riuscita — seleziona e copia manualmente",
    sys_trakt_id: "Client ID",
    sys_trakt_id_desc:
        "Opzionale: lascia vuoto per usare l'accesso integrato Kiseki; compila solo se usi una tua app Trakt",
    sys_trakt_id_placeholder: "Opzionale: Client ID della tua app Trakt",
    sys_trakt_secret: "Client Secret",
    sys_trakt_secret_desc:
        "Opzionale: solo per una tua app Trakt riservata; lascia vuoto per l'accesso con codice dispositivo senza chiave",
    sys_trakt_secret_placeholder: "Opzionale: Client Secret della tua app",
    sys_trakt_host: "Abilita host",
    sys_trakt_host_desc:
        "Parole chiave host separate da virgole, vuoto per disabilitare；es. emby.local, 192.168.1",
    sys_trakt_host_placeholder: "es. localhost, 192.168., emby.example.com",
    sys_trakt_dup: "Consenti contrassegno duplicato",
    sys_trakt_dup_desc:
        "Se attivo, ogni completamento ricontrassegna lo stesso episodio/film; se disattivo, si applica la deduplicazione con limitazione: lo stesso elemento completato di nuovo entro la finestra di limitazione impostata qui sotto viene contrassegnato una sola volta (gli episodi precedenti recuperati sono sempre deduplicati)",
    sys_trakt_dup_throttle: "Limitazione contrassegno duplicato (secondi)",
    sys_trakt_dup_throttle_desc:
        "Attiva quando «Consenti contrassegno duplicato» è disattivo: lo stesso elemento completato di nuovo entro questi secondi viene registrato una sola volta. Minimo 120 s",
    sys_trakt_dup_throttle_invalid:
        "La limitazione deve essere tra 0 e 2.592.000 secondi (30 giorni); corretta automaticamente",
    sys_bangumi: "Tracciamento Bangumi.tv",
    sys_bangumi_sync_note:
        "Al termine della riproduzione, la tua visione viene sincronizzata automaticamente con Bangumi: raggiungere ≥ 80% contrassegna l'episodio corrente come visto, al di sotto non viene contrassegnato; vengono aggiunti anche gli altri episodi della stessa stagione già completati nel tuo server multimediale, senza duplicati. Se non c'è nulla da contrassegnare (< 80% e nessuna cronologia), l'opera viene impostata su «in visione» solo se il tempo di riproduzione effettivo è ≥ 20 secondi, altrimenti viene saltata per evitare aggiunte accidentali.",
    sys_bangumi_enabled: "Abilita sincronizzazione Bangumi",
    sys_bangumi_enabled_desc:
        "Se disattivato, nessun dato di visione viene sincronizzato con Bangumi",
    sys_bangumi_host: "Abilita host",
    sys_bangumi_host_desc:
        "Parole chiave host separate da virgole, vuoto per disabilitare；es. emby.local, 192.168.1",
    sys_bangumi_host_placeholder: "es. localhost, 192.168., emby.example.com",
    sys_bangumi_user: "Nome utente / UID",
    sys_bangumi_user_desc: "Nome utente bgm.tv o le cifre in bgm.tv/user/123456",
    sys_bangumi_user_placeholder: "es. 123456",
    sys_bangumi_token: "Token di accesso",
    sys_bangumi_token_desc:
        "Generato su next.bgm.tv/demo/access-token — lascia vuoto per disabilitare",
    sys_bangumi_token_placeholder: "Lascia vuoto per disabilitare Bangumi",
    sys_bangumi_private: "Collezione privata",
    sys_bangumi_private_desc:
        "Nascondi le voci appena sincronizzate dal tuo profilo pubblico",
    sys_bangumi_genres: "Filtro generi",
    sys_bangumi_genres_desc:
        "Regex confrontata con i generi della serie; vengono sincronizzate solo le serie corrispondenti",
    sys_bangumi_genres_placeholder: "动画|anime",
    sys_bangumi_map: "Mappatura ID",
    sys_bangumi_map_desc:
        "Fissa una serie o un film tmdb/imdb/tvdb a un soggetto Bangumi esatto; ha la massima priorità. Tre formati di stagione: stagione intera (S4), intervallo episodi chiuso (S5E1~S5E50, solo episodi 1–50), intervallo aperto (S5E51++, dall'episodio 51 in poi). E±N a destra sposta l'indice episodio locale al numero di ordinamento Bangumi. Esempi: tmdb:10000|type:tv|S4 -> bgm:20000|E+59; tmdb:10000|type:tv|S5E1~S5E50 -> bgm:20001; tmdb:10000|type:tv|S5E51++ -> bgm:20002; tmdb:10001|type:movie -> bgm:30000. Senza type viene dedotto dalla stagione (una stagione indica TV, altrimenti film)",
    map_placeholder: "tmdb:10000|type:tv|S4 -> bgm:20000|E+59",
    map_check: "Verifica e aggiungi",
    map_remove: "Rimuovi",
    map_copy: "Copia",
    map_group_add: "Nuovo gruppo",
    map_group_name_placeholder: "Nome gruppo",
    map_group_add_confirm: "Crea",
    map_group_delete: "Elimina gruppo",
    map_group_delete_confirm: 'Eliminare il gruppo "{name}" e tutte le sue voci?',
    map_item_delete_title: "Rimuovi voce",
    map_item_delete_confirm: "Rimuovere questa voce?\n{entry}",
    map_group_default_label: "Predefinito",
    map_export: "Esporta",
    map_export_done: "Mappature esportate",
    map_import: "Importa",
    map_import_prefer: "Preferisci importato (sovrascrivi conflitti locali)",
    map_import_done: "Importazione completata: aggiunte {added}, sostituite {replaced}",
    map_import_url: "Importa da URL",
    map_import_url_placeholder: "https://example.com/bangumi_map.json",
    map_import_url_confirm: "Importa",
    cfg_backup_busy: "Backup in corso…",
    cfg_write_in_progress:
        "Un'altra modifica alle impostazioni è ancora in salvataggio — riprova tra un momento",
    cfg_importing: "Importazione…",
    bgm_auto_mark_subject_watched: "Segna come visto automaticamente",
    bgm_auto_mark_subject_watched_desc:
        "Contrassegna automaticamente l'intera voce come vista quando tutti gli episodi principali sono contrassegnati come visti",
    bgm_history_follow_media_server: "La cronologia segue il server multimediale",
    bgm_history_follow_media_server_desc:
        "Quando una stagione del server multimediale corrisponde a più raccolte Bangumi, vengono completate anche le raccolte precedenti contrassegnate come riprodotte dal server. Se disattivato, viene completata solo la raccolta dell'episodio in riproduzione.",
    bgm_date_preference: "Data di messa in onda per l'abbinamento degli episodi",
    bgm_date_preference_desc:
        "Fonte della data di messa in onda usata per abbinare con precisione gli episodi quando le stagioni del server multimediale differiscono dalle raccolte Bangumi (archi divisi, film o lunghe serie continue). TMDB corregge i numeri di episodio errati dovuti ai metadati locali.",
    bgm_date_preference_emby: "Server multimediale (predefinito)",
    bgm_date_preference_tmdb: "TMDB",
    bgm_mark_watching: "Segna come in visione",
    bgm_mark_watching_desc:
        "Attivo: una visione parziale marca l'opera come in visione. Disattivo: lo stato viene aggiornato solo dopo aver completato un episodio.",
    map_err_empty: "Inserisci una mappatura",
    map_err_format: "Formato errato — atteso «LHS -> RHS»",
    map_err_provider: "Origine sconosciuta; sono supportati solo tmdb / imdb / tvdb",
    map_err_provider_id: "ID errato (tmdb/tvdb numerico, imdb inizia con tt)",
    map_err_type: "type deve essere tv o movie",
    map_err_season: "Stagione errata; atteso un intero positivo come S4",
    map_err_ep_range:
        "Intervallo episodi non valido; usa S5E106~S5E157 (chiuso) o S5E158++ (aperto); l'inizio non può essere maggiore della fine",
    map_err_subject: "ID soggetto Bangumi errato; atteso un intero positivo",
    map_err_offset: "Scostamento episodi errato; atteso un intero come E+59 o E-3",
    map_err_movie_season: "Un film non può avere uno scostamento di stagione o episodi",
    map_err_duplicate: "Esiste già una mappatura identica",
    sync_refresh: "Aggiorna autorizzazione",
    sync_refreshing: "Aggiornamento…",
    sync_authorize_opened: "Pagina di autorizzazione aperta — completala nel browser",
    sync_auth_valid: "L'autorizzazione è valida",
    sync_start_service_first: "Avvia prima il servizio",
    sync_refresh_confirm_title: "Aggiorna autorizzazione",
    sync_refresh_confirm_message:
        "Aggiornare ora manualmente l'autorizzazione? Se il token corrente non è valido, la pagina di autorizzazione si aprirà nel browser.",
    sync_refresh_confirm_ok: "Aggiorna",
    sync_test: "Verifica autorizzazione",
    sync_test_desc: "Verifica se le credenziali correnti funzionano",
    sync_testing: "Verifica in corso…",
    sync_test_ok: "L'autorizzazione funziona",
    sync_test_fail:
        "Autorizzazione non riuscita — la configurazione potrebbe essere errata o non ancora autorizzata. Fai clic su «Aggiorna autorizzazione» in alto a destra.",
    sync_incomplete:
        "Configurazione incompleta — compila i campi obbligatori prima di verificare",

    // Config tab (config file + backup / restore / reset / update)
    page_config: "Configurazione",
    cfg_file_title: "File di configurazione",
    cfg_backup_title: "Backup e ripristino",
    cfg_backup_now: "Esegui backup ora",
    cfg_backup_now_desc:
        "Comprimi la configurazione corrente in un backup zip con marca temporale",
    cfg_backup_done: "Configurazione salvata",
    cfg_backup_list: "Backup",
    cfg_backup_list_desc: "Vengono conservati fino a 5 backup — ora {count}",
    cfg_backup_empty: "Ancora nessun backup",
    cfg_view: "Visualizza",
    cfg_restore: "Ripristina",
    cfg_delete: "Elimina",
    cfg_import: "Importa backup",
    cfg_import_desc: "Importa e ripristina la configurazione da un file zip esterno",
    cfg_restore_done: "Configurazione ripristinata",
    cfg_restore_confirm_title: "Ripristina configurazione",
    cfg_restore_confirm_message:
        "Sovrascrivere la configurazione corrente con il backup «{name}»? Questa operazione non può essere annullata.",
    cfg_restore_progress_title: "Ripristino della configurazione",
    cfg_restore_progress_message:
        "La configurazione viene scritta e applicata al servizio locale. Tieni l'app aperta fino al termine.",
    cfg_restore_progress_label: "Applicazione della configurazione {progress}%",
    cfg_restore_progress_waiting: "Completamento dell'applicazione della configurazione…",
    cfg_restore_failed_title: "Ripristino non riuscito",
    cfg_restore_error_ack: "OK",
    cfg_restore_error_read:
        "Impossibile leggere il file di backup. Verifica che esista ancora e sia accessibile.",
    cfg_restore_error_zip:
        "Impossibile analizzare il file di backup. Scegli uno zip di backup della configurazione valido.",
    cfg_restore_error_missing_config:
        "Nel backup manca il contenuto della configurazione. Scegli il file di backup corretto.",
    cfg_restore_error_invalid_config:
        "Il formato della configurazione nel backup non è valido. La configurazione attuale non è stata sovrascritta.",
    cfg_restore_error_write:
        "Impossibile scrivere la configurazione. Controlla spazio su disco e permessi dei file, poi riprova.",
    cfg_restore_error_apply:
        "La configurazione è stata scritta, ma non è stato possibile applicarla al servizio locale. Riavvia l'app e controlla la configurazione.",
    cfg_restore_error_internal:
        "L'attività di ripristino si è interrotta in modo imprevisto. Riavvia l'app e riprova.",
    cfg_restore_error_generic:
        "Impossibile ripristinare la configurazione. Riprova più tardi.",
    cfg_import_confirm_title: "Importa e ripristina configurazione",
    cfg_import_confirm_message:
        "Importare questo backup e sovrascrivere la configurazione corrente? Questa operazione non può essere annullata.",
    cfg_delete_confirm_title: "Elimina backup",
    cfg_delete_confirm_message: "Eliminare il backup «{name}»?",
    cfg_reset_title: "Ripristino",
    cfg_reset: "Ripristina valori predefiniti",
    cfg_reset_desc: "Ripristina tutte le impostazioni ai valori predefiniti",
    cfg_reset_done: "Configurazione ripristinata ai valori predefiniti",
    cfg_reset_confirm_title: "Ripristina configurazione",
    cfg_reset_confirm_message:
        "Ripristinare la configurazione predefinita? La configurazione corrente verrà sovrascritta — questa operazione non può essere annullata.",
    cfg_update_title: "Aggiornamento",
    cfg_update_auto: "Controlla automaticamente gli aggiornamenti",
    cfg_update_auto_desc:
        "All'avvio controlla su GitHub nuove versioni e mostra un suggerimento nella panoramica",
    cfg_update_channel: "Canale di aggiornamento",
    cfg_update_channel_desc:
        "Stable segue le release upstream; Nightly segue le build di sviluppo segnalando comunque le release stabili upstream più recenti",
    cfg_update_channel_stable: "Stable",
    cfg_update_channel_nightly: "Nightly",
    cfg_update_check: "Controlla ora",
    cfg_update_check_desc:
        "Controlla ora su GitHub se è disponibile una versione più recente",
    cfg_update_checking: "Controllo in corso…",
    cfg_update_check_failed:
        "Impossibile controllare gli aggiornamenti. Riprova più tardi.",
    cfg_update_available: "Nuova versione v{version} trovata",
    cfg_update_latest: "Stai usando la versione più recente v{version}",
    cfg_update_current_ver: "Versione corrente",
    cfg_update_latest_ver: "Versione più recente",
    cfg_update_up_to_date: "Aggiornato",
    cfg_update_install: "Scarica e installa",

    // Update banner (overview)
    ov_update_available: "Nuova versione v{version} disponibile",
    ov_update_action: "Installa aggiornamento",
    ov_update_dismiss: "Ignora questa versione",
    ov_update_downloading: "Download aggiornamento in corso…",
    ov_update_failed: "Aggiornamento fallito",
    ov_update_rate_limited:
        "Limite di richieste GitHub raggiunto. Riprova più tardi o cambia nodo di rete.",
    ov_update_checksum_mismatch:
        "Verifica integrità del pacchetto non riuscita (SHA-256 non corrispondente). Installazione annullata; riprova.",
    ov_update_extracting: "Estrazione aggiornamento…",
    ov_update_installing: "Installazione della nuova versione…",
    ov_update_completed: "Aggiornato a {version}",
    ov_update_in_progress: "Aggiornamento già in corso",
    sys_privacy: "Privacy",
    sys_no_progress: "Disabilita segnalazione progresso in tempo reale",
    sys_no_progress_desc:
        "Nessun heartbeat di progresso verso Emby/Jellyfin durante la riproduzione; all'uscita viene segnalata la posizione finale se sotto la soglia di completamento, altrimenti l'elemento viene contrassegnato come visto",
    sys_brand_logo: "Mostra area del brand",
    sys_brand_logo_desc:
        "Nasconde il nome del marchio accanto all'icona Kiseki nella barra superiore; l'icona resta l'interruttore del servizio locale",
    sys_brand_name: "Nome del brand",
    sys_brand_name_desc:
        "Lascia vuoto per usare automaticamente il nome localizzato integrato",
    sys_app_icon: "Icona personalizzata",
    sys_app_icon_desc:
        "Scegli un'immagine PNG per l'icona del brand nella finestra; risoluzione minima 512x512",
    sys_app_icon_choose: "Scegli immagine",
    sys_app_icon_reset: "Ripristina",
    sys_app_icon_saved: "Icona aggiornata",
    sys_app_icon_reset_done: "Icona predefinita ripristinata",
    sys_app_icon_too_small:
        "La risoluzione dell'immagine è troppo bassa ({size}); serve almeno 512x512",
    sys_app_icon_invalid: "Scegli un'immagine PNG valida",
    sys_ui_style: "Stile visivo",
    sys_ui_style_desc:
        "Stile del marchio Kiseki (le 12 palette precedenti restano disponibili)",
    sys_ui_style_classic: "Obsidian",
    sys_ui_style_charcoal: "Charcoal",
    sys_ui_style_slate: "Slate",
    sys_live_backdrop: "Sfocatura sfondo in tempo reale",
    sys_live_backdrop_desc:
        "Disattivata usa un materiale statico per mantenere stabile lo scorrimento; attivata sfoca davvero il contenuto dietro la finestra e richiede più prestazioni",
    sys_material_blur: "Sfocatura sfondo",
    sys_material_blur_desc:
        "Regola il raggio di sfocatura del materiale; valori più alti sfocano di più il contenuto sottostante",
    sys_center_nav: "Centra barra laterale",
    sys_center_nav_desc:
        "Centra verticalmente le schede della barra laterale come gruppo",

    // Log levels
    log_error: "Error — solo arresti anomali",
    log_warn: "Warn — condizioni anomale",
    log_info: "Info — predefinito, funzionamento quotidiano",
    log_debug: "Debug — risoluzione problemi",
    log_trace: "Trace — dettaglio completo",

    // Logs page
    page_logs: "Log",
    logs_app: "Log app",
    logs_mpv: "Log mpv",
    logs_filter: "Filtra…",
    logs_clear: "Svuota",
    logs_clear_confirm: "Confermi?",
    logs_clearing: "Svuotamento…",
    logs_clear_failed: "Impossibile svuotare il registro",
    logs_clear_failed_detail:
        "Impossibile svuotare il registro: {kind}, fase: {stage}, percorso: {path}",
    logs_bottom: "↓ In fondo",
    logs_empty: "In attesa dell'output dei log…",
    logs_no_mpv:
        "Nessun log mpv trovato — fai clic su «Scegli log mpv» per caricarne uno",
    logs_lines: "righe",
    logs_lines_one: "riga",
    logs_loading_older: "Caricamento log meno recenti…",
    logs_scroll_older: "Scorri verso l'alto per caricare i log meno recenti",
    logs_open_folder: "Apri cartella log",
    logs_pick_mpv: "Scegli log mpv",
    logs_reset_mpv: "Ripristina predefinito",
    logs_reset_mpv_title: "Torna al log mpv predefinito nella cartella dei log",
    logs_anon: "Anonimo",
    logs_anon_title:
        "Nascondi ID dispositivo, token, IP, ID utente, host dell'URL e nomi utente Bangumi / Trakt solo nella vista, utile per condividere screenshot; il file di log non viene toccato — l'oscuramento del file segue ancora l'interruttore «Testo sensibile»",

    // About modal
    about_thanks: "Crediti",
    about_thanks_desc: "per l'ispirazione infinita",
    about_version_label: "Versione",

    // Autostart toasts
    autostart_on: "Avvio all'accesso abilitato",
    autostart_off: "Avvio all'accesso disabilitato",

    // Font size options
    font_12: "12px (compatto)",
    font_13: "13px (predefinito)",
    font_14: "14px (comodo)",
    font_15: "15px (grande)",
    font_16: "16px (molto grande)",

    // Download
    page_download: "Download",
    dl_folder: "Cartella download",
    dl_folder_desc: "Lasciare vuoto per usare la cartella predefinita del sistema",
    dl_browse: "Sfoglia…",
    dl_placeholder: "",
    dl_path_error: "Percorso inesistente, verifica l'input",

    // Bangumi duplicate throttle
    sys_bangumi_dup: "Consenti marcature duplicate",
    sys_bangumi_dup_desc:
        "Quando attivato, rimarca lo stesso episodio/film ogni volta che finisci di guardarlo; quando disattivato si attiva la deduplicazione con limitazione: lo stesso elemento viene marcato solo una volta nella finestra di limitazione impostata sotto",
    sys_bangumi_dup_throttle: "Tempo di limitazione marcature duplicate (secondi)",
    sys_bangumi_dup_throttle_desc:
        "Attivo quando Consenti marcature duplicate è disattivato: lo stesso elemento viene registrato al massimo una volta entro questo numero di secondi; minimo 120 secondi",
    sys_bangumi_dup_throttle_invalid:
        "La limitazione deve essere tra 0 e 2.592.000 secondi (30 giorni); corretta automaticamente",

    // TMDB
    sys_tmdb: "Integrazione TMDB",
    sys_tmdb_key: "Chiave API",
    sys_tmdb_key_desc:
        "Chiave API TMDB per recuperare i metadati mancanti dal server multimediale durante la sincronizzazione.",
    sys_tmdb_api_link: "Crea una chiave API",
    sys_tmdb_key_placeholder: "",

    // ── Brand refresh (v7) — English fallback ────────────────────────────────
    nav_top_overview: "Home",
    nav_top_play: "Play",
    nav_top_sync: "Sync",
    nav_top_logs: "Logs",
    nav_top_prefs: "Prefs",
    sub_player: "Player",
    sub_version_prefer: "Versione e sottotitoli",
    sub_bangumi: "Bangumi",
    sub_trakt: "Trakt",
    sub_logs_app: "Kiseki Log",
    sub_logs_mpv: "mpv Log",
    sub_prefs_system: "Sistema",
    sub_prefs_network: "Rete e download",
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
    ov_home_facade_records_sub: "Caduto il sipario, questo istante resta.",
    ov_home_timeline_lift: "Vedi Timeline",
    ov_home_curtain_pull: "Mostra quadrante",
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
    tag_add_duplicate: "Le voci duplicate vengono saltate",
    tag_add_invalid: "Inserisci una voce valida",
    tag_add_failed: "Salvataggio non riuscito — l'input è stato conservato; riprova",
    sync_host_scope_wildcard:
        "«.» significa tutti i server e non può essere aggiunto qui: scegli «Tutti i server» sopra o rimuovilo",
    trakt_queued: "In coda: {action} — verrà eseguito al termine della modifica in corso",
    trakt_queued_cancel: "Annulla coda",
    trakt_queued_dropped: "Azione in coda annullata: {action}",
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
    sys_nav_layout: "Layout di navigazione",
    sys_nav_layout_desc:
        "Usa la barra superiore per impostazione predefinita o passa alla barra laterale richiudibile",
    sys_nav_layout_topbar: "Barra superiore",
    sys_nav_layout_console: "Barra laterale",
    sys_platform_columns: "Colonne piattaforma",
    sys_platform_columns_desc:
        "Flusso compatto in linea per impostazione predefinita, o colonne fisse allineate per Bangumi / Trakt",
    sys_platform_columns_compact: "Compatto",
    sys_platform_columns_equal: "Colonne uguali",
    sys_air_depth: "Profondità dell'aria",
    sys_air_depth_desc: "Luce superiore neutra e atmosfera inferiore tenue",
    side_collapse: "Comprimi barra laterale",
    side_expand: "Espandi barra laterale",
    ov_day_meta: "{date} · {count} elementi",
    ov_day_meta_one: "{date} · {count} elemento",
    ov_day_count: "{count} elementi",
    ov_day_count_one: "{count} elemento",
    ov_day_fail_count: "{count} non riusciti",
    ov_day_fail_jump_tip: "Vai ai record non riusciti di oggi",
    ov_today_digest: "Oggi",
    ov_today_tick_failed: "Sincronizzazione non riuscita",
    ov_recent_sync_extra_items: "Recuperati {count} elementi",
    ov_recent_sync_extra_items_one: "Recuperato {count} elemento",

    // Settings IA & unified proxy
    sub_prefs_appearance: "Aspetto",
    sub_sync_records: "Cronologia e notifiche",
    sub_logs_settings: "Impostazioni log",
    pl_playlist: "Playlist",
    app_group_theme: "Tema e colori",
    app_group_layout: "Navigazione e layout",
    app_group_display: "Schermo e tipografia",
    app_group_motion: "Atmosfera e animazioni",
    net_proxy_address: "Indirizzo proxy",
    net_proxy_address_desc:
        "Valido per richieste HTTP/HTTPS e mpv. Accetta http://, https:// o host:port (predefinito http://); SOCKS5 non supportato. Lascia vuoto per disattivare",
    net_proxy_err_scheme:
        "Lo schema proxy {scheme}:// non è supportato — usa http:// o https://",
    net_proxy_err_invalid:
        "Indirizzo proxy non valido — inserisci ad es. 127.0.0.1:7890 o http://127.0.0.1:7890",
    net_proxy_https_notice:
        "https:// usa TLS verso il server proxy stesso (i proxy locali usano di solito http://) e mpv ha supporto limitato per proxy https://",
    net_proxy_legacy_split_notice:
        "Sono ancora attivi valori HTTP/HTTPS separati precedenti; premi Invio o fai clic su Unifica e salva",
    net_proxy_unify_save: "Unifica e salva",
    net_proxy_legacy_single_notice:
        "Only one legacy proxy field is set: API requests use it only for that protocol, but mpv already uses it for all media (including HTTP and private-network targets, with no bypass). Press Enter or click Unify & Save to apply it to both HTTP and HTTPS",
    sys_silent_start_disabled_desc:
        "Attiva prima l'avvio automatico — l'avvio silenzioso vale solo all'accesso; l'avvio manuale mostra sempre la finestra principale",
};
