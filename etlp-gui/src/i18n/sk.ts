import { zhCN } from "./zh-CN";

export const sk: typeof zhCN = {
    ...zhCN,
    ov_addr_copy_failed: "Failed to copy local address",
    vp_filter_checking: "Checking…",
    ov_recent_sync: "Posledná synchronizácia",
    ov_recent_sync_clear: "Vymazať",
    ov_recent_sync_clear_failed: "Failed to clear recent sync history",
    ov_recent_sync_empty: "Žiadna nedávna aktivita synchronizácie",
    ov_recent_sync_completed: "Synchronizácia pozretia",
    ov_recent_sync_backfill: "Doplnenie histórie",
    ov_recent_sync_already: "Už pozreté",
    ov_recent_sync_failed: "Chyba synchronizácie",
    ov_recent_sync_open_mapping_tip: "Otvoriť mapovanie ID Bangumi a pridať pravidlo",
    ov_recent_sync_search_bangumi: "Hľadať {target} na Bangumi",
    ov_recent_sync_open_link_tip: "Otvoriť odkaz",
    ov_recent_sync_multi_bgm: "{count} položiek Bangumi",
    ov_recent_sync_movie: "Film",
    ov_recent_sync_backfill_eps: "Doplnené {range}",
    ov_recent_sync_plus_eps: "Doplnené {count} ep.",
    ov_recent_sync_plus_eps_one: "Doplnené {count} ep.",
    sys_notifications: "Notifikácie",
    sys_sync_notify_mode: "Notifikácie výsledkov synchronizácie",
    sys_sync_notify_mode_desc:
        "Určuje, či zobrazovať desktopové notifikácie pre výsledky synchronizácie Bangumi / Trakt (agregované na maximálne jedno vyskakovacie okno na reláciu)",
    sys_local_playback_history: "Lokálna história prehrávania",
    sys_local_playback_history_desc:
        "Ukladať dokončené prehrávanie bez výsledkov synchronizácie do lokálnej histórie",
    sys_sync_notify_off: "Vypnuté",
    sys_sync_notify_failure_only: "Iba chyby",
    sys_sync_notify_all: "Všetky výsledky",

    // App
    app_name: "Kiseki",

    // Common
    add: "Pridať",
    add_placeholder: "Napíšte a stlačte Enter na pridanie",
    open_dir: "Otvoriť priečinok",
    loading: "Načítava sa konfigurácia…",

    // Overview
    page_overview: "Prehľad",
    ov_service: "Lokálna služba",
    ov_running: "Beží",
    ov_stopped: "Zastavená",
    ov_port: "Port",
    ov_port_desc: "Lokálna adresa počúvania",
    ov_uptime: "Doba behu",
    ov_uptime_desc: "Od spustenia služby",
    ov_address: "Adresa",
    ov_address_desc: "Iba localhost",
    ov_config: "Nastavenia",
    ov_config_file: "Konfiguračný súbor",
    ov_config_file_desc: "Zobraziť alebo otvoriť v externom editore",
    ov_edit_config: "Upraviť konfiguráciu",
    ov_restart: "Reštartovať službu",
    ov_restart_desc:
        "Zastaviť službu, uvoľniť zdroje a reštartovať s najnovšou konfiguráciou",
    ov_about: "O aplikácii",
    ov_about_desc: "Informácie o verzii a poďakovania open source",
    ov_view: "Zobraziť",
    ov_start: "Spustiť",
    ov_stop: "Zastaviť",

    // Toasts
    toast_started: "Služba spustená na porte {port}",
    toast_stopped: "Služba zastavená",
    toast_restarted: "Služba reštartovaná na porte {port}",
    toast_start_failed: "Službu sa nepodarilo spustiť",
    toast_stop_failed: "Službu sa nepodarilo zastaviť",
    toast_restart_failed: "Službu sa nepodarilo reštartovať",
    toast_open_failed: "Nepodarilo sa otvoriť",
    sync_not_configured: "Ešte nie je nakonfigurované — najprv vyplňte polia",

    // Player
    page_player: "Prehrávač",
    pl_type: "Typ prehrávača",
    pl_type_desc: "Vyberte lokálny prehrávač médií",
    pl_startup: "Možnosti spustenia",
    pl_fullscreen: "Celá obrazovka",
    pl_fullscreen_desc: "Spustiť prehrávač v režime celej obrazovky",
    pl_mute: "Spustiť stlmené",
    pl_mute_desc: "Spustiť stlmené (mpv --mute=yes)",
    pl_pretty_title: "Pekný názov",
    pl_pretty_title_desc: "Pridať názov servera pred názov okna prehrávača",
    pl_kill_start: "Ukončiť pri spustení",
    pl_kill_start_desc: "Ukončiť existujúce procesy prehrávača pri spustení",
    pl_path: "Cesta k prehrávaču",
    pl_path_desc:
        "Voliteľné — nechajte prázdne na použitie prehrávača zo systémovej PATH",
    pl_browse: "Prehľadávať…",
    pl_path_error: "Cesta sa nenašla — skontrolujte zadanie",
    pl_progress_support:
        "Hlásenie priebehu: mpv / IINA sú plne podporované — živé aktualizácie počas prehrávania, zápis pozície pokračovania pri ukončení, označenie ako pozreté, synchronizácia s Trakt / Bangumi a sledovanie podľa epizód. Ostatné prehrávače zapisujú iba konečnú pozíciu a synchronizujú pri ukončení, bez živého hlásenia počas prehrávania; VLC prehráva celú sériu súvisle, MPC a dandanplay sú pre jednu epizódu a spätné načítanie pozície v PotPlayer je iba pre Windows",
    pl_playback: "Prehrávanie a označovanie",
    pl_completion_percent: "Hranica dokončenia (%)",
    pl_completion_percent_desc:
        "Označiť ako pozreté a synchronizovať s Bangumi / Trakt, keď postup pozerania dosiahne alebo prekročí toto percento; pod ním sa pozícia uloží na pokračovanie (predvolené 90 %, rozsah 1–100).",
    pl_completion_percent_invalid: "Hranica dokončenia musí byť medzi 1 a 100",
    pl_resume_rewind_sec: "Vrátenie pri pokračovaní (s)",
    pl_resume_rewind_sec_desc:
        "Počet sekúnd vrátenia pri ukladaní nedokončenej pozície pokračovania; 0 uloží presnú pozíciu zastavenia (predvolené 2, rozsah 0–60).",
    pl_resume_rewind_sec_invalid:
        "Vrátenie pri pokračovaní musí byť medzi 0 a 60 sekundami",
    pl_chapters_priority: "Vkladanie kapitol z cloudu (mpv)",
    pl_chapters_priority_desc:
        "Určuje, ako sa značky úvodu, titulkov a kapitol z Emby/Jellyfin vkladajú do mpv: ponechať vložené kapitoly a vkladať len vtedy, keď žiadne nie sú (predvolené), vždy prepísať kapitolami z cloudu alebo zakázať.",
    pl_chapters_priority_fallback: "Najprv vložené (záloha)",
    pl_chapters_priority_override: "Najprv cloud (prepísať)",
    pl_chapters_priority_off: "Vypnuté",

    // Version prefer
    page_vp: "Preferencia verzie",
    vp_priority: "Poradie priority verzií",
    vp_keywords: "Štítky verzie",
    vp_keywords_desc:
        "Ak pre rovnakú epizódu existuje viac súborov, vyhrá ten, ktorého cesta zodpovedá štítku najvyššie v zozname. Príklad: «TeamX → GroupA → StreamB» — ak sú dostupné všetky tri verzie, vyberie sa TeamX; ak nie — GroupA; a tak ďalej",
    vp_keywords_placeholder: "napr. TeamX, GroupA, StreamB",
    vp_playlist: "Použiť na zoznam skladieb",
    vp_playlist_desc: "Použiť prioritu verzie pri vytváraní zoznamu skladieb",
    vp_subtitle: "Preferencia titulkov",
    vp_sub_priority: "Priorita titulkov",
    vp_sub_priority_desc: "Zhodovať kľúčové slová stôp titulkov v poradí",
    vp_sub_priority_placeholder: "napr. Zjednodušená, CHS",
    vp_sub_extract: "Extrakcia titulkov medzi verziami",
    vp_sub_extract_desc:
        "Extrahovať titulky z iných verzií, keď sa v aktuálnej nenašli žiadne",
    vp_sub_extract_placeholder: "napr. CHS, Zjednodušená",
    vp_limits: "Limity zoznamu skladieb",
    vp_max_eps: "Max. epizód na reláciu",
    vp_max_eps_desc:
        "Epizódy sa po dosiahnutí tohto limitu odrežú; 0 alebo prázdne znamená neobmedzene (odporúčané: 10 – 100)",
    vp_filter: "Odtlačok verzie",
    vp_filter_desc:
        "Extrahuje vlastnosti verzie z cesty aktuálne prehrávaného súboru ako «odtlačok». Do playlistu sa pridajú len epizódy, ktorých cesty obsahujú presne rovnakú sadu vlastností, čím sa celá séria uzamkne na rovnakú verziu. Príklad: ak regex zodpovedá «TeamX» a «1080p» v aktuálnom súbore, zahrnuté sú len epizódy obsahujúce obe slová (prázdne = vypnuté)",
    vp_filter_placeholder: "napr. |TeamX|1080p|CHS",
    vp_filter_valid: "Platný regulárny výraz",
    vp_filter_invalid: "Neplatný regulárny výraz",

    // Network
    page_network: "Sieť",
    net_proxy_http: "HTTP proxy",
    net_proxy_https: "HTTPS proxy",
    net_proxy_socks5: "SOCKS5 proxy",
    net_proxy_desc:
        "Iba host:port; vložte celú URL pre automatické rozpoznanie schémy; nechajte prázdne pre zakázanie",
    net_proxy_https_desc:
        "Používa sa pre šifrované (HTTPS) spojenia; ak je prázdne, použije sa HTTP proxy; rovnaký formát ako HTTP",
    net_proxy_socks5_desc:
        "Smeruje všetku prevádzku protokolov; ideálne pre siete bez HTTP tunela; nechajte prázdne pre zakázanie",
    net_proxy_enabled: "Povoliť proxy",
    net_proxy_enabled_desc:
        "Pri deaktivácii sa URL zachová, ale všetky spojenia sú priame; privátne IP adresy (192.168.x, 10.x) vždy automaticky obchádzajú proxy",
    net_skip_tls: "Preskočiť overenie TLS",
    net_skip_tls_desc: "Pre samopodpísané mediálne servery — nezabezpečené",
    net_redirect: "Detekcia presmerovaní",
    net_redirect_hosts: "Hostitelia na sondovanie presmerovaní",
    net_redirect_hosts_desc:
        "URL streamu týchto hostiteľov sa pred odovzdaním prehrávaču sondujú na presmerovania 30x (predvolene prázdne)",

    // System
    page_system: "Systém",
    sys_appearance: "Vzhľad",
    sys_theme: "Motív",
    sys_theme_desc: "Svetlý, tmavý alebo podľa systému",
    sys_lang: "Jazyk",
    sys_lang_desc: "Jazyk zobrazenia rozhrania",
    sys_theme_system: "Systém",
    sys_theme_light: "Svetlý",
    sys_theme_dark: "Tmavý",
    sys_lang_system: "Systém",
    sys_display: "Zobrazenie",
    sys_font_size: "Veľkosť písma",
    sys_font_size_desc: "Upraviť veľkosť textu rozhrania",
    sys_zoom: "Mierka rozhrania",
    sys_zoom_desc:
        "Celkové priblíženie HiDPI / vysokého rozlíšenia — aktuálny DPR: {dpr}",
    sys_font: "Písmo rozhrania",
    sys_font_desc: "Vyberte písmo rozhrania",
    sys_font_default: "Predvolené (system-ui)",
    sys_startup: "Spustenie",
    sys_autostart: "Spustiť pri prihlásení",
    sys_autostart_desc: "Automaticky spustiť aplikáciu po prihlásení",
    sys_silent_start: "Tiché spustenie",
    sys_silent_start_desc:
        "Spustiť skryté v lište len pri automatickom spustení; manuálne spustenie vždy zobrazí hlavné okno",
    sys_service: "Local Service",
    sys_listen_port: "Listen Port",
    sys_listen_port_desc:
        "Port used by the browser userscript to reach the local service. Changing it restarts the service automatically and must match the userscript port.",
    sys_listen_port_invalid: "Port must be between 1 and 65535; corrected automatically",
    sys_logs_title: "Záznamy",
    sys_log_level: "Úroveň záznamu",
    sys_log_level_desc: "Nastavte na Debug pre podrobnejší výstup pri riešení problémov",
    sys_log_max_size: "Max. veľkosť záznamu (MB)",
    sys_log_max_size_desc:
        "Prejsť na nový súbor, keď aktuálny prekročí túto veľkosť (20 – 200 MB)",
    sys_log_max_size_capped: "Obmedzené na maximum 200 MB",
    sys_log_max_size_floored: "Zvýšené na minimum 20 MB",
    sys_log_max_files: "Max. súborov záznamu",
    sys_log_max_files_desc:
        "Počet rotovaných súborov záznamu na uchovanie (1 – 14); najstarší sa odstráni",
    sys_log_max_files_capped: "Obmedzené na maximum 14 súborov",
    sys_log_mask: "Maskovať citlivé tokeny",
    sys_log_mask_desc: "Nahradiť citlivý text v záznamoch zástupnými symbolmi",
    sys_cache: "Vyrovnávacia pamäť",
    sys_cache_size: "Aktuálna veľkosť vyrovnávacej pamäte",
    sys_cache_size_desc:
        "Miesto na disku použité záznamami a inou vyrovnávacou pamäťou počas behu",
    sys_cache_clear: "Vymazať vyrovnávaciu pamäť",
    sys_cache_clear_desc: "Vyprázdniť súbory záznamu na uvoľnenie miesta na disku",
    cache_confirm_title: "Vymazať vyrovnávaciu pamäť",
    cache_confirm_message:
        "Pred vymazaním vyrovnávacej pamäte sa musí služba zastaviť, inak môžu byť práve zapisované záznamy nekonzistentné. Potvrdzujete, že služba je zastavená, a pokračujete?",
    cache_confirm_ok: "Vymazať",
    cache_confirm_cancel: "Zrušiť",
    cache_stop_first: "Pred vymazaním vyrovnávacej pamäte zastavte službu",
    cache_cleared: "Vyrovnávacia pamäť vymazaná, uvoľnené {size}",
    sys_general: "Všeobecné",
    sys_about: "O aplikácii",
    sys_about_desc: "Informácie o verzii a poďakovania open source",
    sys_download: "Sťahovania",
    sys_speed_limit: "Limit rýchlosti (MiB/s)",
    sys_speed_limit_desc:
        "Obmedzuje šírku pásma použitú sťahovaním a vyrovnávacou pamäťou predbežného načítania (MiB/s); 0 = neobmedzene",
    sys_download_note:
        "Predbežné načítanie a režim sťahovania spúšťajú príkazy používateľského skriptu prehliadača, neprepínajú sa tu: „ukladať do vyrovnávacej pamäte počas prehrávania” v skripte je predbežné načítanie a „iba stiahnuť” je režim sťahovania; režim sťahovania tiež vyžaduje, aby účet vášho mediálneho servera povoľoval sťahovanie zdrojov",
    sys_trakt: "Scrobbling Trakt.tv",
    sys_trakt_sync_note:
        "Keď sa prehrávanie skončí, vaše sledovanie sa automaticky synchronizuje s Trakt: dosiahnutie približne 80 % alebo viac označí epizódu ako pozretú, pod tým zostáva neoznačená; označia sa aj ostatné epizódy tej istej série, ktoré ste už dokončili na svojom mediálnom serveri, bez duplikovania už existujúcich. Pod 80 % sa vaša pozícia zapamätá, aby ste mohli pokračovať neskôr, a ďalšia epizóda sa zobrazí v sekcii „Pokračovať v sledovaní”; opätovné pozretie tej istej epizódy ju zaznamená znova — či je povolený krátky časový odstup, riadi prepínač „povoliť duplikáty” nižšie.",
    sys_trakt_enabled: "Povoliť synchronizáciu Trakt",
    sys_trakt_enabled_desc:
        "Po vypnutí sa žiadne údaje o sledovaní nebudú synchronizovať do Trakt",
    sys_trakt_setup_copy_failed: "Kopírovanie zlyhalo — vyberte a skopírujte ručne",
    sys_trakt_id: "Client ID",
    sys_trakt_id_desc:
        "Voliteľné: nechajte prázdne pre vstavané prihlásenie Kiseki; vyplňte len pri vlastnej aplikácii Trakt",
    sys_trakt_id_placeholder: "Voliteľné: Client ID vlastnej aplikácie Trakt",
    sys_trakt_secret: "Client Secret",
    sys_trakt_secret_desc:
        "Voliteľné: len pre vlastnú dôvernú aplikáciu Trakt; nechajte prázdne pre prihlásenie kódom zariadenia bez kľúča",
    sys_trakt_secret_placeholder: "Voliteľné: Client Secret vlastnej aplikácie",
    sys_trakt_host: "Povoliť hostiteľa",
    sys_trakt_host_desc:
        "Kľúčové slová hostiteľov oddelené čiarkami, nechajte prázdne na zakázanie；napr. emby.local, 192.168.1",
    sys_trakt_host_placeholder: "napr. localhost, 192.168., emby.example.com",
    sys_trakt_dup: "Povoliť duplicitné označovanie",
    sys_trakt_dup_desc:
        "Keď je zapnuté, každé dokončenie znova označí tú istú epizódu/film; keď je vypnuté, použije sa odstránenie duplikátov s obmedzením: tá istá položka dokončená znova v rámci okna obmedzenia nastaveného nižšie sa označí iba raz (dodatočne doplnené skoršie epizódy sa vždy deduplikujú)",
    sys_trakt_dup_throttle: "Obmedzenie duplicitného označovania (sekundy)",
    sys_trakt_dup_throttle_desc:
        "Účinné, keď je „Povoliť duplicitné označovanie” vypnuté: tá istá položka dokončená znova v rámci tohto počtu sekúnd sa zaznamená iba raz. Minimum 120 s",
    sys_trakt_dup_throttle_invalid:
        "Obmedzenie musí byť medzi 0 a 2 592 000 sekundami (30 dní); automaticky opravené",
    sys_bangumi: "Sledovanie Bangumi.tv",
    sys_bangumi_sync_note:
        "Keď sa prehrávanie skončí, vaše sledovanie sa automaticky synchronizuje s Bangumi: dosiahnutie ≥ 80 % označí aktuálnu epizódu ako pozretú, pod tým zostáva neoznačená; označia sa aj ostatné epizódy tej istej série, ktoré ste ukončili na médiaserveri, bez duplikovania. Keď nie je čo označiť (< 80 % a žiadna história), dielo sa nastaví na „pozerám” len ak efektívna doba prehrávania je ≥ 20 sekúnd, inak sa preskočí, aby sa predišlo náhodným zápisom.",
    sys_bangumi_enabled: "Povoliť synchronizáciu Bangumi",
    sys_bangumi_enabled_desc:
        "Po vypnutí sa žiadne údaje o sledovaní nebudú synchronizovať do Bangumi",
    sys_bangumi_host: "Povoliť hostiteľa",
    sys_bangumi_host_desc:
        "Kľúčové slová hostiteľov oddelené čiarkami, nechajte prázdne na zakázanie；napr. emby.local, 192.168.1",
    sys_bangumi_host_placeholder: "napr. localhost, 192.168., emby.example.com",
    sys_bangumi_user: "Používateľské meno / UID",
    sys_bangumi_user_desc: "Používateľské meno bgm.tv alebo číslice v bgm.tv/user/123456",
    sys_bangumi_user_placeholder: "napr. 123456",
    sys_bangumi_token: "Prístupový token",
    sys_bangumi_token_desc:
        "Vygenerovaný na next.bgm.tv/demo/access-token — nechajte prázdne na zakázanie",
    sys_bangumi_token_placeholder: "Nechajte prázdne na zakázanie Bangumi",
    sys_bangumi_private: "Súkromná zbierka",
    sys_bangumi_private_desc:
        "Skryť novo synchronizované položky z vášho verejného profilu",
    sys_bangumi_genres: "Filter žánrov",
    sys_bangumi_genres_desc:
        "Regulárny výraz porovnávaný so žánrami seriálu; synchronizujú sa iba zodpovedajúce seriály",
    sys_bangumi_genres_placeholder: "动画|anime",
    sys_bangumi_map: "Mapovanie ID",
    sys_bangumi_map_desc:
        "Pripnúť seriál alebo film tmdb/imdb/tvdb na presný predmet Bangumi; má najvyššiu prioritu. Tri formáty sezóny: celá sezóna (S4), uzavretý rozsah epizód (S5E1~S5E50, len epizódy 1–50), otvorený rozsah (S5E51++, od epizódy 51 ďalej). E±N vpravo posúva lokálny index epizódy na poradové číslo Bangumi. Príklady: tmdb:10000|type:tv|S4 -> bgm:20000|E+59; tmdb:10000|type:tv|S5E1~S5E50 -> bgm:20001; tmdb:10000|type:tv|S5E51++ -> bgm:20002; tmdb:10001|type:movie -> bgm:30000. Bez type sa odvodí zo sezóny (sezóna znamená TV, inak film)",
    map_placeholder: "tmdb:10000|type:tv|S4 -> bgm:20000|E+59",
    map_check: "Skontrolovať a pridať",
    map_remove: "Odstrániť",
    map_copy: "Kopírovať",
    map_group_add: "Nová skupina",
    map_group_name_placeholder: "Názov skupiny",
    map_group_add_confirm: "Vytvoriť",
    map_group_delete: "Odstrániť skupinu",
    map_group_delete_confirm: "Odstrániť skupinu „{name}” a všetky jej záznamy?",
    map_item_delete_title: "Odstrániť záznam",
    map_item_delete_confirm: "Odstrániť tento záznam?\n{entry}",
    map_group_default_label: "Predvolená",
    map_export: "Exportovať",
    map_export_done: "Mapovania exportované",
    map_import: "Importovať",
    map_import_prefer: "Prednosť importu (prepísať lokálne konflikty)",
    map_import_done: "Import dokončený: pridané {added}, nahradené {replaced}",
    map_import_url: "Importovať z URL",
    map_import_url_placeholder: "https://example.com/bangumi_map.json",
    map_import_url_confirm: "Importovať",
    cfg_backup_busy: "Zálohovanie…",
    cfg_write_in_progress:
        "Iná zmena nastavení sa ešte ukladá — skúste to o chvíľu znova",
    cfg_importing: "Importovanie…",
    bgm_auto_mark_subject_watched: "Automaticky označiť ako videné",
    bgm_auto_mark_subject_watched_desc:
        "Automaticky označí celú položku ako videnú, keď sú všetky jej hlavné epizódy označené ako videné",
    bgm_history_follow_media_server: "História sleduje multimediálny server",
    bgm_history_follow_media_server_desc:
        "Keď sezóna multimediálneho servera zodpovedá viacerým zbierkam Bangumi, doplnia sa aj skoršie zbierky označené serverom ako prehraté. Pri vypnutí sa doplní iba zbierka aktuálne sledovanej epizódy.",
    bgm_date_preference: "Dátum vysielania na párovanie epizód",
    bgm_date_preference_desc:
        "Zdroj dátumu vysielania používaný na presné párovanie epizód, keď sa sezóny mediálneho servera líšia od kolekcií Bangumi (napr. rozdelené dejové oblúky, filmy alebo dlhé súvislé seriály). Výber TMDB opraví nesprávne čísla epizód spôsobené lokálnymi metadátami.",
    bgm_date_preference_emby: "Mediálny server (predvolené)",
    bgm_date_preference_tmdb: "TMDB",
    bgm_mark_watching: "Označiť ako pozerané",
    bgm_mark_watching_desc:
        "Zapnuté: čiastočné sledovanie označí dielo ako pozerané. Vypnuté: stav sa aktualizuje len po úplnom zhliadnutí epizódy.",
    map_err_empty: "Zadajte mapovanie",
    map_err_format: "Chybný formát — očakávané „LHS -> RHS”",
    map_err_provider: "Neznámy zdroj; podporované sú iba tmdb / imdb / tvdb",
    map_err_provider_id: "Nesprávne ID (tmdb/tvdb číselné, imdb začína na tt)",
    map_err_type: "type musí byť tv alebo movie",
    map_err_season: "Nesprávna séria; očakávané kladné celé číslo ako S4",
    map_err_ep_range:
        "Neplatný rozsah epizód; použite S5E106~S5E157 (uzavretý) alebo S5E158++ (otvorený); začiatok nesmie byť väčší ako koniec",
    map_err_subject: "Nesprávne ID predmetu Bangumi; očakávané kladné celé číslo",
    map_err_offset: "Nesprávny posun epizód; očakávané celé číslo ako E+59 alebo E-3",
    map_err_movie_season: "Film nemôže mať posun série ani epizódy",
    map_err_duplicate: "Identické mapovanie už existuje",
    sync_refresh: "Obnoviť autorizáciu",
    sync_refreshing: "Obnovuje sa…",
    sync_authorize_opened: "Stránka autorizácie otvorená — dokončite ju v prehliadači",
    sync_auth_valid: "Autorizácia je platná",
    sync_start_service_first: "Najprv spustite službu",
    sync_refresh_confirm_title: "Obnoviť autorizáciu",
    sync_refresh_confirm_message:
        "Obnoviť autorizáciu manuálne teraz? Ak je aktuálny token neplatný, stránka autorizácie sa otvorí vo vašom prehliadači.",
    sync_refresh_confirm_ok: "Obnoviť",
    sync_test: "Skontrolovať autorizáciu",
    sync_test_desc: "Skontrolovať, či aktuálne prihlasovacie údaje fungujú",
    sync_testing: "Kontroluje sa…",
    sync_test_ok: "Autorizácia funguje",
    sync_test_fail:
        "Autorizácia zlyhala — konfigurácia môže byť nesprávna alebo ešte nie je autorizovaná. Kliknite na „Obnoviť autorizáciu” vpravo hore.",
    sync_incomplete: "Konfigurácia je neúplná — pred kontrolou vyplňte povinné polia",

    // Config tab (config file + backup / restore / reset / update)
    page_config: "Konfigurácia",
    cfg_file_title: "Konfiguračný súbor",
    cfg_backup_title: "Zálohovanie a obnova",
    cfg_backup_now: "Zálohovať teraz",
    cfg_backup_now_desc:
        "Zabaliť aktuálnu konfiguráciu do zálohy zip s časovou pečiatkou",
    cfg_backup_done: "Konfigurácia zálohovaná",
    cfg_backup_list: "Zálohy",
    cfg_backup_list_desc: "Uchováva sa až 5 záloh — teraz {count}",
    cfg_backup_empty: "Zatiaľ žiadne zálohy",
    cfg_view: "Zobraziť",
    cfg_restore: "Obnoviť",
    cfg_delete: "Odstrániť",
    cfg_import: "Importovať zálohu",
    cfg_import_desc: "Importovať a obnoviť konfiguráciu z externého súboru zip",
    cfg_restore_done: "Konfigurácia obnovená",
    cfg_restore_confirm_title: "Obnoviť konfiguráciu",
    cfg_restore_confirm_message:
        "Prepísať aktuálnu konfiguráciu zálohou „{name}”? Toto sa nedá vrátiť späť.",
    cfg_restore_progress_title: "Obnovuje sa konfigurácia",
    cfg_restore_progress_message:
        "Konfigurácia sa zapisuje a uplatňuje na lokálnu službu. Nechajte aplikáciu otvorenú, kým sa to nedokončí.",
    cfg_restore_progress_label: "Uplatňuje sa konfigurácia {progress}%",
    cfg_restore_progress_waiting: "Dokončuje sa uplatnenie konfigurácie…",
    cfg_restore_failed_title: "Obnovenie zlyhalo",
    cfg_restore_error_ack: "OK",
    cfg_restore_error_read:
        "Záložný súbor sa nepodarilo prečítať. Skontrolujte, či stále existuje a je prístupný.",
    cfg_restore_error_zip:
        "Záložný súbor sa nepodarilo spracovať. Vyberte platný zip so zálohou konfigurácie.",
    cfg_restore_error_missing_config:
        "V zálohe chýba obsah konfigurácie. Vyberte správny záložný súbor.",
    cfg_restore_error_invalid_config:
        "Formát konfigurácie v zálohe je neplatný. Vaša aktuálna konfigurácia nebola prepísaná.",
    cfg_restore_error_write:
        "Konfiguráciu sa nepodarilo zapísať. Skontrolujte miesto na disku a oprávnenia súborov a skúste to znova.",
    cfg_restore_error_apply:
        "Konfigurácia bola zapísaná, ale nepodarilo sa ju uplatniť na lokálnu službu. Reštartujte aplikáciu a skontrolujte konfiguráciu.",
    cfg_restore_error_internal:
        "Úloha obnovenia sa neočakávane zastavila. Reštartujte aplikáciu a skúste to znova.",
    cfg_restore_error_generic: "Konfiguráciu sa nepodarilo obnoviť. Skúste to neskôr.",
    cfg_import_confirm_title: "Importovať a obnoviť konfiguráciu",
    cfg_import_confirm_message:
        "Importovať túto zálohu a prepísať aktuálnu konfiguráciu? Toto sa nedá vrátiť späť.",
    cfg_delete_confirm_title: "Odstrániť zálohu",
    cfg_delete_confirm_message: "Odstrániť zálohu „{name}”?",
    cfg_reset_title: "Obnovenie",
    cfg_reset: "Obnoviť predvolené",
    cfg_reset_desc: "Obnoviť všetky nastavenia na predvolené hodnoty",
    cfg_reset_done: "Konfigurácia obnovená na predvolené",
    cfg_reset_confirm_title: "Obnoviť konfiguráciu",
    cfg_reset_confirm_message:
        "Obnoviť na predvolenú konfiguráciu? Aktuálna konfigurácia sa prepíše — toto sa nedá vrátiť späť.",
    cfg_update_title: "Aktualizácia",
    cfg_update_auto: "Automaticky kontrolovať aktualizácie",
    cfg_update_auto_desc:
        "Pri spustení skontrolovať nové vydania na GitHub a zobraziť tip v prehľade",
    cfg_update_channel: "Kanál aktualizácií",
    cfg_update_channel_desc:
        "Stable sleduje upstream vydania; Nightly sleduje vývojové zostavenia a naďalej zobrazuje aj novšie stabilné upstream vydania",
    cfg_update_channel_stable: "Stable",
    cfg_update_channel_nightly: "Nightly",
    cfg_update_check: "Skontrolovať teraz",
    cfg_update_check_desc: "Skontrolovať novšiu verziu na GitHub práve teraz",
    cfg_update_checking: "Kontroluje sa…",
    cfg_update_check_failed:
        "Nepodarilo sa skontrolovať aktualizácie. Skúste to znova neskôr.",
    cfg_update_available: "Nová verzia v{version} nájdená",
    cfg_update_latest: "Máte najnovšiu verziu v{version}",
    cfg_update_current_ver: "Aktuálna verzia",
    cfg_update_latest_ver: "Najnovšia verzia",
    cfg_update_up_to_date: "Aktuálna verzia",
    cfg_update_install: "Stiahnuť a nainštalovať",

    // Update banner (overview)
    ov_update_available: "Dostupná nová verzia v{version}",
    ov_update_action: "Nainštalovať aktualizáciu",
    ov_update_dismiss: "Ignorovať túto verziu",
    ov_update_downloading: "Sťahovanie aktualizácie…",
    ov_update_failed: "Aktualizácia zlyhala",
    ov_update_rate_limited:
        "Bol dosiahnutý limit požiadaviek GitHub. Skúste to znova neskôr alebo prepnite sieťový uzol.",
    ov_update_checksum_mismatch:
        "Overenie integrity balíka zlyhalo (nezhoda SHA-256). Inštalácia bola zrušená; skúste to znova.",
    ov_update_extracting: "Rozbaľovanie aktualizácie…",
    ov_update_installing: "Inštaluje sa nová verzia…",
    ov_update_completed: "Aktualizované na {version}",
    ov_update_in_progress: "Aktualizácia už prebieha",
    sys_privacy: "Súkromie",
    sys_no_progress: "Vypnúť hlásenie priebehu v reálnom čase",
    sys_no_progress_desc:
        "Počas prehrávania sa do Emby/Jellyfin neposielajú srdcové signály priebehu; pri ukončení sa nahlási konečná pozícia, ak je pod prahom dokončenia, inak sa položka označí ako videná",
    sys_brand_logo: "Zobraziť oblasť značky",
    sys_brand_logo_desc:
        "Skryje názov značky vedľa ikony Kiseki v hornej lište; samotná ikona zostáva prepínačom lokálnej služby",
    sys_brand_name: "Názov značky",
    sys_brand_name_desc:
        "Nechajte prázdne, ak chcete automaticky použiť vstavaný lokalizovaný názov",
    sys_app_icon: "Vlastná ikona",
    sys_app_icon_desc:
        "Vyberte obrázok PNG pre ikonu značky v okne; minimálne rozlíšenie 512x512",
    sys_app_icon_choose: "Vybrať obrázok",
    sys_app_icon_reset: "Obnoviť",
    sys_app_icon_saved: "Ikona aktualizovaná",
    sys_app_icon_reset_done: "Predvolená ikona obnovená",
    sys_app_icon_too_small:
        "Rozlíšenie obrázka je príliš nízke ({size}); vyžaduje sa aspoň 512x512",
    sys_app_icon_invalid: "Vyberte platný PNG obrázok",
    sys_ui_style: "Vizuálny štýl",
    sys_ui_style_desc:
        "Štýl značky Kiseki (všetkých 12 starších paliet je stále dostupných)",
    sys_ui_style_classic: "Obsidian",
    sys_ui_style_charcoal: "Charcoal",
    sys_ui_style_slate: "Slate",
    sys_live_backdrop: "Živé rozmazanie pozadia",
    sys_live_backdrop_desc:
        "Vypnuté používa statický materiál, aby bolo posúvanie stabilné; zapnuté skutočne rozmazáva obsah za oknom a vyžaduje vyšší výkon",
    sys_material_blur: "Rozmazanie pozadia",
    sys_material_blur_desc:
        "Upravte polomer rozmazania materiálu; vyššie hodnoty viac rozmažú obsah pod oknom",
    sys_center_nav: "Vycentrovať bočný panel",
    sys_center_nav_desc: "Vertikálne vycentrovať karty bočného panela ako skupinu",

    // Log levels
    log_error: "Error — iba pády",
    log_warn: "Warn — abnormálne stavy",
    log_info: "Info — predvolené, bežná prevádzka",
    log_debug: "Debug — riešenie problémov",
    log_trace: "Trace — úplné detaily",

    // Logs page
    page_logs: "Záznamy",
    logs_app: "Záznam aplikácie",
    logs_mpv: "Záznam mpv",
    logs_filter: "Filtrovať…",
    logs_clear: "Vymazať",
    logs_clear_confirm: "Naozaj vymazať?",
    logs_clearing: "Vymazáva sa…",
    logs_clear_failed: "Vymazanie denníka zlyhalo",
    logs_clear_failed_detail:
        "Vymazanie denníka zlyhalo: {kind}, fáza: {stage}, cesta: {path}",
    logs_bottom: "↓ Dole",
    logs_empty: "Čaká sa na výstup záznamu…",
    logs_no_mpv:
        "Nenašiel sa žiadny záznam mpv — kliknite na „Vybrať záznam mpv” na načítanie",
    logs_lines: "riadkov",
    logs_lines_one: "riadok",
    logs_loading_older: "Načítavajú sa staršie záznamy…",
    logs_scroll_older: "Posuňte nahor na načítanie starších záznamov",
    logs_open_folder: "Otvoriť priečinok záznamov",
    logs_pick_mpv: "Vybrať záznam mpv",
    logs_reset_mpv: "Obnoviť predvolené",
    logs_reset_mpv_title: "Prepnúť späť na predvolený záznam mpv v priečinku záznamov",
    logs_anon: "Anonymne",
    logs_anon_title:
        "Skryť ID zariadenia, tokeny, IP, ID používateľa, hostiteľa URL a používateľské mená Bangumi / Trakt iba v zobrazení, vhodné na zdieľanie snímok obrazovky; súbor záznamu zostáva nedotknutý — cenzúra súboru sa naďalej riadi prepínačom „Citlivý text”",

    // About modal
    about_thanks: "Poďakovania",
    about_thanks_desc: "za nekonečnú inšpiráciu",
    about_version_label: "Verzia",

    // Autostart toasts
    autostart_on: "Spustenie pri prihlásení povolené",
    autostart_off: "Spustenie pri prihlásení zakázané",

    // Font size options
    font_12: "12px (kompaktné)",
    font_13: "13px (predvolené)",
    font_14: "14px (pohodlné)",
    font_15: "15px (veľké)",
    font_16: "16px (veľmi veľké)",

    // Download
    page_download: "Sťahovanie",
    dl_folder: "Priečinok sťahovania",
    dl_folder_desc: "Nechajte prázdne pre predvolený priečinok systému",
    dl_browse: "Prehľadávať…",
    dl_placeholder: "",
    dl_path_error: "Cesta neexistuje, skontrolujte vstup",

    // Bangumi duplicate throttle
    sys_bangumi_dup: "Povoliť duplicitné označenia",
    sys_bangumi_dup_desc:
        "Keď je zapnuté, znovu označí rovnaký diel/film pri každom dokončení sledovania; keď je vypnuté, aktivuje sa deduplication s obmedzením: rovnaká položka sa označí iba raz v okne obmedzenia nastaveného nižšie",
    sys_bangumi_dup_throttle: "Čas obmedzenia duplicitných označení (sekundy)",
    sys_bangumi_dup_throttle_desc:
        "Aktívne keď Povoliť duplicitné označenia je vypnuté: rovnaká položka sa zaznamená najviac raz v tomto počte sekúnd; minimálne 120 sekúnd",
    sys_bangumi_dup_throttle_invalid:
        "Obmedzenie musí byť medzi 0 a 2 592 000 sekundami (30 dní); automaticky opravené",

    // TMDB
    sys_tmdb: "Integrácia TMDB",
    sys_tmdb_key: "Kľúč API",
    sys_tmdb_key_desc:
        "Kľúč API TMDB na načítanie chýbajúcich metadát z mediálneho servera počas synchronizácie.",
    sys_tmdb_api_link: "Vytvoriť kľúč API",
    sys_tmdb_key_placeholder: "",

    // ── Brand refresh (v7) — English fallback ────────────────────────────────
    nav_top_overview: "Domov",
    nav_top_play: "Play",
    nav_top_sync: "Sync",
    nav_top_logs: "Logs",
    nav_top_prefs: "Prefs",
    sub_player: "Player",
    sub_version_prefer: "Verzia a titulky",
    sub_bangumi: "Bangumi",
    sub_trakt: "Trakt",
    sub_logs_app: "Kiseki Log",
    sub_logs_mpv: "mpv Log",
    sub_prefs_system: "Systém",
    sub_prefs_network: "Sieť a sťahovanie",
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
    ov_home_facade_records_sub: "Po spadnutí opony tento okamih zostáva.",
    ov_home_timeline_lift: "Zobraziť Timeline",
    ov_home_curtain_pull: "Zobraziť ciferník",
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
    tag_add_duplicate: "Duplicitné položky sa preskakujú",
    tag_add_invalid: "Zadajte platnú položku",
    tag_add_failed: "Nepodarilo sa uložiť — vstup zostáva zachovaný; skúste znova",
    sync_host_scope_wildcard:
        "„.“ znamená všetky servery a nedá sa sem pridať — vyberte vyššie „Všetky servery“ alebo ju odstráňte",
    trakt_queued: "Vo fronte: {action} — spustí sa po dokončení aktuálnej zmeny",
    trakt_queued_cancel: "Zrušiť front",
    trakt_queued_dropped: "Akcia vo fronte bola zrušená: {action}",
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
    sys_nav_layout: "Rozloženie navigácie",
    sys_nav_layout_desc:
        "Predvolene horná lišta alebo prepnutie na zbaliteľný bočný panel",
    sys_nav_layout_topbar: "Horná lišta",
    sys_nav_layout_console: "Bočný panel",
    sys_platform_columns: "Stĺpce platforiem",
    sys_platform_columns_desc:
        "Predvolene kompaktné usporiadanie v riadku alebo pevné stĺpce zarovnané podľa Bangumi / Trakt",
    sys_platform_columns_compact: "Kompaktné",
    sys_platform_columns_equal: "Rovnaké stĺpce",
    sys_air_depth: "Hĺbka vzduchu",
    sys_air_depth_desc: "Neutrálne horné zvýraznenie a jemná spodná atmosféra",
    side_collapse: "Zbaliť bočnú lištu",
    side_expand: "Rozbaliť bočnú lištu",
    ov_day_meta: "{date} · {count} položiek",
    ov_day_meta_one: "{date} · {count} položka",
    ov_day_count: "{count} položiek",
    ov_day_count_one: "{count} položka",
    ov_day_fail_count: "{count} zlyhaných",
    ov_day_fail_jump_tip: "Prejsť na dnešné zlyhané záznamy",
    ov_today_digest: "Dnes",
    ov_today_tick_failed: "Synchronizácia zlyhala",
    ov_recent_sync_extra_items: "Doplnených {count} položiek",
    ov_recent_sync_extra_items_one: "Doplnená {count} položka",

    // Settings IA & unified proxy
    sub_prefs_appearance: "Vzhľad",
    sub_sync_records: "Záznamy a upozornenia",
    sub_logs_settings: "Nastavenia denníka",
    pl_playlist: "Zoznam skladieb",
    app_group_theme: "Motív a farby",
    app_group_layout: "Navigácia a rozloženie",
    app_group_display: "Zobrazenie a písmo",
    app_group_motion: "Atmosféra a pohyb",
    net_proxy_address: "Adresa proxy",
    net_proxy_address_desc:
        "Platí pre požiadavky HTTP/HTTPS aj mpv. Podporuje http://, https:// alebo host:port (predvolene http://); SOCKS5 nie je podporovaný. Prázdne vypne",
    net_proxy_err_scheme:
        "Protokol proxy {scheme}:// nie je podporovaný — použite http:// alebo https://",
    net_proxy_err_invalid:
        "Neplatná adresa proxy — zadajte napr. 127.0.0.1:7890 alebo http://127.0.0.1:7890",
    net_proxy_https_notice:
        "https:// znamená TLS priamo k proxy serveru (lokálne proxy zvyčajne používajú http://) a mpv má obmedzenú podporu pre https:// proxy",
    net_proxy_legacy_split_notice:
        "Stále platia staršie oddelené hodnoty HTTP/HTTPS proxy; stlačte Enter alebo Zjednotiť a uložiť",
    net_proxy_unify_save: "Zjednotiť a uložiť",
    net_proxy_legacy_single_notice:
        "Only one legacy proxy field is set: API requests use it only for that protocol, but mpv already uses it for all media (including HTTP and private-network targets, with no bypass). Press Enter or click Unify & Save to apply it to both HTTP and HTTPS",
    sys_silent_start_disabled_desc:
        "Najprv zapnite automatické spustenie — tichý štart platí len pri prihlásení; manuálne spustenie vždy otvorí hlavné okno",
};
