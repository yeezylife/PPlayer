import { zhCN } from "./zh-CN";

export const pl: typeof zhCN = {
    ...zhCN,
    ov_addr_copy_failed: "Failed to copy local address",
    vp_filter_checking: "Checking…",
    ov_recent_sync: "Ostatnia synchronizacja",
    ov_recent_sync_clear: "Wyczyść",
    ov_recent_sync_clear_failed: "Failed to clear recent sync history",
    ov_recent_sync_empty: "Brak ostatniej aktywności synchronizacji",
    ov_recent_sync_completed: "Synchronizacja obejrzanych",
    ov_recent_sync_backfill: "Uzupełnienie historii",
    ov_recent_sync_already: "Już obejrzane",
    ov_recent_sync_failed: "Błąd synchronizacji",
    ov_recent_sync_open_mapping_tip: "Otwórz mapowanie ID Bangumi, aby dodać regułę",
    ov_recent_sync_search_bangumi: "Szukaj {target} w Bangumi",
    ov_recent_sync_open_link_tip: "Otwórz link",
    ov_recent_sync_multi_bgm: "{count} pozycji Bangumi",
    ov_recent_sync_movie: "Film",
    ov_recent_sync_backfill_eps: "Uzupełniono {range}",
    ov_recent_sync_plus_eps: "Uzupełniono {count} odc.",
    ov_recent_sync_plus_eps_one: "Uzupełniono {count} odc.",
    sys_notifications: "Powiadomienia",
    sys_sync_notify_mode: "Powiadomienia o wynikach synchronizacji",
    sys_sync_notify_mode_desc:
        "Określa, czy wyświetlać powiadomienia pulpitu dla wyników synchronizacji Bangumi / Trakt (łączone w maksymalnie jedno okno na sesję)",
    sys_local_playback_history: "Lokalna historia odtwarzania",
    sys_local_playback_history_desc:
        "Zapisuj ukończone odtwarzanie bez wyników synchronizacji w lokalnej historii",
    sys_sync_notify_off: "Wyłączone",
    sys_sync_notify_failure_only: "Tylko błędy",
    sys_sync_notify_all: "Wszystkie wyniki",

    // App
    app_name: "Kiseki",

    // Common
    add: "Dodaj",
    add_placeholder: "Wpisz i naciśnij Enter, aby dodać",
    open_dir: "Otwórz folder",
    loading: "Ładowanie konfiguracji…",

    // Overview
    page_overview: "Przegląd",
    ov_service: "Usługa lokalna",
    ov_running: "Działa",
    ov_stopped: "Zatrzymana",
    ov_port: "Port",
    ov_port_desc: "Lokalny adres nasłuchu",
    ov_uptime: "Czas działania",
    ov_uptime_desc: "Od uruchomienia usługi",
    ov_address: "Adres",
    ov_address_desc: "Tylko localhost",
    ov_config: "Konfiguracja",
    ov_config_file: "Plik konfiguracyjny",
    ov_config_file_desc: "Wyświetl lub otwórz w zewnętrznym edytorze",
    ov_edit_config: "Edytuj konfigurację",
    ov_restart: "Uruchom ponownie usługę",
    ov_restart_desc:
        "Zatrzymaj usługę, zwolnij zasoby i uruchom ponownie z najnowszą konfiguracją",
    ov_about: "O programie",
    ov_about_desc: "Informacje o wersji i podziękowania dla open source",
    ov_view: "Wyświetl",
    ov_start: "Uruchom",
    ov_stop: "Zatrzymaj",

    // Toasts
    toast_started: "Usługa uruchomiona na porcie {port}",
    toast_stopped: "Usługa zatrzymana",
    toast_restarted: "Usługa uruchomiona ponownie na porcie {port}",
    toast_start_failed: "Uruchomienie usługi nie powiodło się",
    toast_stop_failed: "Zatrzymanie usługi nie powiodło się",
    toast_restart_failed: "Ponowne uruchomienie usługi nie powiodło się",
    toast_open_failed: "Otwarcie nie powiodło się",
    sync_not_configured: "Jeszcze nie skonfigurowano — najpierw wypełnij pola",

    // Player
    page_player: "Odtwarzacz",
    pl_type: "Typ odtwarzacza",
    pl_type_desc: "Wybierz lokalny odtwarzacz multimediów",
    pl_startup: "Opcje uruchamiania",
    pl_fullscreen: "Pełny ekran",
    pl_fullscreen_desc: "Uruchom odtwarzacz w trybie pełnoekranowym",
    pl_mute: "Uruchom wyciszony",
    pl_mute_desc: "Uruchom wyciszony (mpv --mute=yes)",
    pl_pretty_title: "Ładny tytuł",
    pl_pretty_title_desc: "Dodaj nazwę serwera na początku tytułu okna odtwarzacza",
    pl_kill_start: "Zamknij przy uruchamianiu",
    pl_kill_start_desc: "Zakończ istniejące procesy odtwarzacza przy uruchamianiu",
    pl_path: "Ścieżka odtwarzacza",
    pl_path_desc: "Opcjonalne — zostaw puste, aby użyć odtwarzacza z systemowego PATH",
    pl_browse: "Przeglądaj…",
    pl_path_error: "Nie znaleziono ścieżki — sprawdź dane wejściowe",
    pl_progress_support:
        "Raportowanie postępu: mpv / IINA są w pełni obsługiwane — aktualizacje w czasie rzeczywistym podczas odtwarzania, zapis pozycji wznowienia przy wyjściu, oznaczanie jako obejrzane, synchronizacja z Trakt / Bangumi i śledzenie według odcinków. Inne odtwarzacze zapisują tylko końcową pozycję i synchronizują przy wyjściu, bez raportowania w czasie rzeczywistym; VLC odtwarza cały sezon po kolei, MPC i dandanplay dla jednego odcinka, odczyt pozycji w PotPlayer działa tylko na Windows",
    pl_playback: "Odtwarzanie i oznaczanie",
    pl_completion_percent: "Próg ukończenia (%)",
    pl_completion_percent_desc:
        "Oznacz jako obejrzane i synchronizuj z Bangumi / Trakt, gdy postęp oglądania osiągnie lub przekroczy ten procent; poniżej pozycja jest zapisywana do wznowienia (domyślnie 90%, zakres 1–100).",
    pl_completion_percent_invalid: "Próg ukończenia musi być między 1 a 100",
    pl_resume_rewind_sec: "Cofnięcie przy wznowieniu (s)",
    pl_resume_rewind_sec_desc:
        "Liczba sekund cofania przy zapisywaniu nieukończonej pozycji wznowienia; 0 zapisuje dokładną pozycję zatrzymania (domyślnie 2, zakres 0–60).",
    pl_resume_rewind_sec_invalid:
        "Cofnięcie przy wznowieniu musi być między 0 a 60 sekund",
    pl_chapters_priority: "Wstrzykiwanie rozdziałów z chmury (mpv)",
    pl_chapters_priority_desc:
        "Kontroluje, jak znaczniki intro, napisów końcowych i rozdziałów z Emby/Jellyfin są wstrzykiwane do mpv: zachowaj osadzone rozdziały i wstrzykuj tylko, gdy ich nie ma (domyślnie), zawsze nadpisuj rozdziałami z chmury albo wyłącz.",
    pl_chapters_priority_fallback: "Najpierw osadzone (zapasowo)",
    pl_chapters_priority_override: "Najpierw chmura (nadpisz)",
    pl_chapters_priority_off: "Wyłączone",

    // Version prefer
    page_vp: "Preferencje wersji",
    vp_priority: "Kolejność priorytetów wersji",
    vp_keywords: "Etykiety wersji",
    vp_keywords_desc:
        "Gdy dla tego samego odcinka istnieje wiele plików, wybierany jest ten, którego ścieżka odpowiada etykiecie najwyżej w liście. Przykład: «TeamX → GroupA → StreamB» — jeśli dostępne są wszystkie trzy wersje, wybierany jest TeamX; jeśli nie — GroupA; i tak dalej",
    vp_keywords_placeholder: "np. TeamX, GroupA, StreamB",
    vp_playlist: "Zastosuj do playlisty",
    vp_playlist_desc: "Użyj preferencji wersji przy tworzeniu playlisty",
    vp_subtitle: "Preferencje napisów",
    vp_sub_priority: "Priorytet napisów",
    vp_sub_priority_desc: "Dopasuj słowa kluczowe ścieżek napisów po kolei",
    vp_sub_priority_placeholder: "np. Simplified, CHS",
    vp_sub_extract: "Wyodrębnianie napisów między wersjami",
    vp_sub_extract_desc:
        "Wyodrębnij napisy z innych wersji, gdy nie znaleziono ich w bieżącej",
    vp_sub_extract_placeholder: "np. CHS, Simplified",
    vp_limits: "Limity playlisty",
    vp_max_eps: "Maks. odcinków na sesję",
    vp_max_eps_desc:
        "Odcinki są przycinane po osiągnięciu tego limitu; 0 lub puste oznacza brak limitu (zalecane: 10–100)",
    vp_filter: "Odcisk palca wersji",
    vp_filter_desc:
        "Wyodrębnia cechy wersji ze ścieżki aktualnie odtwarzanego pliku jako «odcisk palca». Do playlisty dodawane są tylko odcinki, których ścieżki zawierają dokładnie ten sam zestaw cech, blokując cały sezon do tej samej wersji. Przykład: jeśli regex pasuje do «TeamX» i «1080p» w bieżącym pliku, uwzględniane są tylko odcinki zawierające oba słowa (puste = wyłączone)",
    vp_filter_placeholder: "np. |TeamX|1080p|CHS",
    vp_filter_valid: "Prawidłowe wyrażenie regularne",
    vp_filter_invalid: "Nieprawidłowe wyrażenie regularne",

    // Network
    page_network: "Sieć",
    net_proxy_http: "Proxy HTTP",
    net_proxy_https: "Proxy HTTPS",
    net_proxy_socks5: "Proxy SOCKS5",
    net_proxy_desc:
        "Wpisz tylko host:port; wklej pełny URL dla automatycznego wykrycia schematu; zostaw puste aby wyłączyć",
    net_proxy_https_desc:
        "Używany dla szyfrowanych połączeń (HTTPS); jeśli pusty, przełącza się na proxy HTTP; ten sam format co HTTP",
    net_proxy_socks5_desc:
        "Przekierowuje cały ruch protokołów; idealny dla sieci bez tunelu HTTP; zostaw puste, aby wyłączyć",
    net_proxy_enabled: "Włącz proxy",
    net_proxy_enabled_desc:
        "Po wyłączeniu URL jest zachowany, ale wszystkie połączenia są bezpośrednie; prywatne adresy IP (192.168.x, 10.x) są zawsze automatycznie pomijane",
    net_skip_tls: "Pomiń weryfikację TLS",
    net_skip_tls_desc:
        "Dla serwerów multimedialnych z certyfikatami samopodpisanymi — niebezpieczne",
    net_redirect: "Wykrywanie przekierowań",
    net_redirect_hosts: "Hosty do sprawdzania przekierowań",
    net_redirect_hosts_desc:
        "Adresy URL strumieni tych hostów są sprawdzane pod kątem przekierowania 30x przed wysłaniem do odtwarzacza (domyślnie puste)",

    // System
    page_system: "System",
    sys_appearance: "Wygląd",
    sys_theme: "Motyw",
    sys_theme_desc: "Jasny, ciemny lub systemowy",
    sys_lang: "Język",
    sys_lang_desc: "Język interfejsu",
    sys_theme_system: "Systemowy",
    sys_theme_light: "Jasny",
    sys_theme_dark: "Ciemny",
    sys_lang_system: "Systemowy",
    sys_display: "Wyświetlacz",
    sys_font_size: "Rozmiar czcionki",
    sys_font_size_desc: "Dostosuj rozmiar tekstu interfejsu",
    sys_zoom: "Powiększenie interfejsu",
    sys_zoom_desc:
        "Ogólne skalowanie dla HiDPI / wysokiej rozdzielczości — bieżący DPR: {dpr}",
    sys_font: "Czcionka interfejsu",
    sys_font_desc: "Wybierz czcionkę interfejsu",
    sys_font_default: "Domyślna (system-ui)",
    sys_startup: "Uruchamianie",
    sys_autostart: "Uruchom przy logowaniu",
    sys_autostart_desc: "Automatycznie uruchamiaj aplikację przy logowaniu do systemu",
    sys_silent_start: "Ciche uruchamianie",
    sys_silent_start_desc:
        "Uruchamiaj ukryte w zasobniku tylko przy autostarcie; ręczne uruchomienie zawsze pokazuje główne okno",
    sys_service: "Local Service",
    sys_listen_port: "Listen Port",
    sys_listen_port_desc:
        "Port used by the browser userscript to reach the local service. Changing it restarts the service automatically and must match the userscript port.",
    sys_listen_port_invalid: "Port must be between 1 and 65535; corrected automatically",
    sys_logs_title: "Dzienniki",
    sys_log_level: "Poziom dziennika",
    sys_log_level_desc:
        "Ustaw Debug, aby uzyskać bardziej szczegółowe dane wyjściowe podczas debugowania",
    sys_log_max_size: "Maks. rozmiar dziennika (MB)",
    sys_log_max_size_desc:
        "Przełącz na nowy plik, gdy bieżący przekroczy ten rozmiar (20–200 MB)",
    sys_log_max_size_capped: "Ograniczono do maksymalnie 200 MB",
    sys_log_max_size_floored: "Podwyższono do minimum 20 MB",
    sys_log_max_files: "Maks. plików dziennika",
    sys_log_max_files_desc:
        "Liczba rotowanych plików dziennika do zachowania (1–14); najstarszy jest usuwany",
    sys_log_max_files_capped: "Ograniczono do maksymalnie 14 plików",
    sys_log_mask: "Maskuj wrażliwe tokeny",
    sys_log_mask_desc: "Zastąp wrażliwy tekst w dziennikach symbolami zastępczymi",
    sys_cache: "Pamięć podręczna",
    sys_cache_size: "Bieżący rozmiar pamięci podręcznej",
    sys_cache_size_desc:
        "Miejsce na dysku używane przez dzienniki i inną pamięć podręczną środowiska wykonawczego",
    sys_cache_clear: "Wyczyść pamięć podręczną",
    sys_cache_clear_desc: "Opróżnij pliki dziennika, aby zwolnić miejsce na dysku",
    cache_confirm_title: "Wyczyść pamięć podręczną",
    cache_confirm_message:
        "Usługa musi być zatrzymana przed wyczyszczeniem pamięci podręcznej, w przeciwnym razie zapisywane dzienniki mogą stać się niespójne. Czy potwierdzasz, że usługa jest zatrzymana i chcesz kontynuować?",
    cache_confirm_ok: "Wyczyść",
    cache_confirm_cancel: "Anuluj",
    cache_stop_first: "Zatrzymaj usługę przed wyczyszczeniem pamięci podręcznej",
    cache_cleared: "Pamięć podręczna wyczyszczona, zwolniono {size}",
    sys_general: "Ogólne",
    sys_about: "O programie",
    sys_about_desc: "Informacje o wersji i podziękowania dla open source",
    sys_download: "Pobieranie",
    sys_speed_limit: "Limit prędkości (MiB/s)",
    sys_speed_limit_desc:
        "Ogranicza przepustowość używaną przez pobieranie i wstępne buforowanie (MiB/s); 0 = bez limitu",
    sys_download_note:
        "Wstępne buforowanie i tryb pobierania są uruchamiane poleceniami skryptu użytkownika przeglądarki, a nie tutaj: 'buforuj podczas odtwarzania' w skrypcie to wstępne buforowanie, a 'tylko pobierz' to tryb pobierania; tryb pobierania wymaga również, aby konto serwera multimediów zezwalało na pobieranie zasobów",
    sys_trakt: "Scrobbling Trakt.tv",
    sys_trakt_sync_note:
        "Po zakończeniu odtwarzania Twoje oglądanie jest automatycznie synchronizowane z Trakt: osiągnięcie około 80% lub więcej oznacza odcinek jako obejrzany, mniej pozostaje nieoznaczone; inne odcinki tego samego sezonu, które ukończyłeś na serwerze multimediów, są również oznaczane, bez duplikowania istniejących. Poniżej 80% Twoja pozycja jest zapamiętywana do wznowienia później, a następny odcinek pojawia się w 'Kontynuuj oglądanie'; ponowne odtworzenie tego samego odcinka zapisuje go ponownie — czy dozwolony jest krótki interwał kontrolowany jest przez przełącznik 'zezwalaj na duplikaty' poniżej.",
    sys_trakt_enabled: "Włącz synchronizację Trakt",
    sys_trakt_enabled_desc:
        "Po wyłączeniu żadne dane oglądania nie będą synchronizowane z Trakt",
    sys_trakt_setup_copy_failed:
        "Kopiowanie nie powiodło się — zaznacz i skopiuj ręcznie",
    sys_trakt_id: "Client ID",
    sys_trakt_id_desc:
        "Opcjonalnie: pozostaw puste, aby użyć wbudowanego logowania Kiseki; wypełnij tylko dla własnej aplikacji Trakt",
    sys_trakt_id_placeholder: "Opcjonalnie: Client ID własnej aplikacji Trakt",
    sys_trakt_secret: "Client Secret",
    sys_trakt_secret_desc:
        "Opcjonalnie: tylko dla własnej poufnej aplikacji Trakt; pozostaw puste dla logowania kodem urządzenia bez klucza",
    sys_trakt_secret_placeholder: "Opcjonalnie: Client Secret własnej aplikacji",
    sys_trakt_host: "Włącz hosta",
    sys_trakt_host_desc:
        "Słowa kluczowe hosta oddzielone przecinkami, puste aby wyłączyć；np. emby.local, 192.168.1",
    sys_trakt_host_placeholder: "np. localhost, 192.168., emby.example.com",
    sys_trakt_dup: "Zezwalaj na ponowne oznaczanie",
    sys_trakt_dup_desc:
        "Gdy włączone, każde ukończenie ponownie oznacza ten sam odcinek/film; gdy wyłączone, stosowana jest deduplikacja z ograniczeniem: ten sam element ukończony ponownie w oknie ograniczenia poniżej jest oznaczany tylko raz (wcześniejsze odcinki backfill są zawsze deduplikowane)",
    sys_trakt_dup_throttle: "Ograniczenie ponownego oznaczania (sekundy)",
    sys_trakt_dup_throttle_desc:
        "Aktywne gdy 'Zezwalaj na ponowne oznaczanie' jest wyłączone: ten sam element ukończony ponownie w ciągu tej liczby sekund jest oznaczany tylko raz. Minimum 120 s",
    sys_trakt_dup_throttle_invalid:
        "Ograniczenie musi być między 0 a 2 592 000 sekund (30 dni); poprawiono automatycznie",
    sys_bangumi: "Śledzenie Bangumi.tv",
    sys_bangumi_sync_note:
        "Po zakończeniu odtwarzania Twoje oglądanie jest automatycznie synchronizowane z Bangumi: osiągnięcie ≥ 80% oznacza bieżący odcinek jako obejrzany, poniżej pozostaje nieoznaczony; inne odcinki tego samego sezonu ukończone na serwerze multimediów są również dodawane bez duplikatów. Jeśli nie ma nic do oznaczenia (< 80% i brak historii), dzieło jest ustawiane jako 'oglądam' tylko jeśli efektywny czas odtwarzania wynosi ≥ 20 sekund, w przeciwnym razie jest pomijane, aby zapobiec przypadkowym wpisom.",
    sys_bangumi_enabled: "Włącz synchronizację Bangumi",
    sys_bangumi_enabled_desc:
        "Po wyłączeniu żadne dane oglądania nie będą synchronizowane z Bangumi",
    sys_bangumi_host: "Włącz hosta",
    sys_bangumi_host_desc:
        "Słowa kluczowe hosta oddzielone przecinkami, puste aby wyłączyć；np. emby.local, 192.168.1",
    sys_bangumi_host_placeholder: "np. localhost, 192.168., emby.example.com",
    sys_bangumi_user: "Nazwa użytkownika / UID",
    sys_bangumi_user_desc: "Nazwa użytkownika bgm.tv lub cyfry w bgm.tv/user/123456",
    sys_bangumi_user_placeholder: "np. 123456",
    sys_bangumi_token: "Token dostępu",
    sys_bangumi_token_desc:
        "Generowany na next.bgm.tv/demo/access-token — zostaw puste, aby wyłączyć",
    sys_bangumi_token_placeholder: "Zostaw puste, aby wyłączyć Bangumi",
    sys_bangumi_private: "Prywatna kolekcja",
    sys_bangumi_private_desc:
        "Ukryj nowo zsynchronizowane wpisy z Twojego publicznego profilu",
    sys_bangumi_genres: "Filtr gatunków",
    sys_bangumi_genres_desc:
        "Wyrażenie regularne dopasowane do gatunków serialu; synchronizowane są tylko pasujące seriale",
    sys_bangumi_genres_placeholder: "动画|anime",
    sys_bangumi_map: "Mapowanie ID",
    sys_bangumi_map_desc:
        "Przypnij serial lub film z tmdb/imdb/tvdb do dokładnego obiektu Bangumi; ma najwyższy priorytet. Trzy formaty sezonu: cały sezon (S4), zamknięty zakres odcinków (S5E1~S5E50, tylko odcinki 1–50), otwarty zakres (S5E51++, od odcinka 51 włącznie). E±N po prawej przesuwa lokalny indeks odcinka na numer sortowania Bangumi. Przykłady: tmdb:10000|type:tv|S4 -> bgm:20000|E+59; tmdb:10000|type:tv|S5E1~S5E50 -> bgm:20001; tmdb:10000|type:tv|S5E51++ -> bgm:20002; tmdb:10001|type:movie -> bgm:30000. Bez type wnioskuje z sezonu (obecność sezonu = TV, inaczej film)",
    map_placeholder: "tmdb:10000|type:tv|S4 -> bgm:20000|E+59",
    map_check: "Sprawdź i dodaj",
    map_remove: "Usuń",
    map_copy: "Kopiuj",
    map_group_add: "Nowa grupa",
    map_group_name_placeholder: "Nazwa grupy",
    map_group_add_confirm: "Utwórz",
    map_group_delete: "Usuń grupę",
    map_group_delete_confirm: 'Usunąć grupę „{name}" i wszystkie jej wpisy?',
    map_item_delete_title: "Usuń wpis",
    map_item_delete_confirm: "Usunąć ten wpis?\n{entry}",
    map_group_default_label: "Domyślna",
    map_export: "Eksportuj",
    map_export_done: "Mapowania wyeksportowane",
    map_import: "Importuj",
    map_import_prefer: "Preferuj importowane (nadpisz lokalne konflikty)",
    map_import_done: "Import zakończony: dodano {added}, zastąpiono {replaced}",
    map_import_url: "Importuj z URL",
    map_import_url_placeholder: "https://example.com/bangumi_map.json",
    map_import_url_confirm: "Importuj",
    cfg_backup_busy: "Tworzenie kopii zapasowej…",
    cfg_write_in_progress:
        "Inna zmiana ustawień jest jeszcze zapisywana — spróbuj ponownie za chwilę",
    cfg_importing: "Importowanie…",
    bgm_auto_mark_subject_watched: "Automatyczne oznaczanie jako obejrzane",
    bgm_auto_mark_subject_watched_desc:
        "Automatycznie oznacza całą pozycję jako obejrzaną, gdy wszystkie jej główne odcinki są oznaczone jako obejrzane",
    bgm_history_follow_media_server: "Historia podąża za serwerem multimediów",
    bgm_history_follow_media_server_desc:
        "Gdy sezon serwera multimediów odpowiada kilku kolekcjom Bangumi, uzupełniane są również wcześniejsze kolekcje oznaczone przez serwer jako odtworzone. Po wyłączeniu uzupełniana jest tylko kolekcja oglądanego odcinka.",
    bgm_date_preference: "Data emisji do dopasowywania odcinków",
    bgm_date_preference_desc:
        "Źródło daty emisji używane do dokładnego dopasowywania odcinków, gdy sezony serwera multimediów różnią się od kolekcji Bangumi (np. podzielone wątki, filmy lub długie ciągłe serie). Wybór TMDB poprawia błędne numery odcinków spowodowane lokalnymi metadanymi.",
    bgm_date_preference_emby: "Serwer multimediów (domyślnie)",
    bgm_date_preference_tmdb: "TMDB",
    bgm_mark_watching: "Oznacz jako oglądane",
    bgm_mark_watching_desc:
        "Włączone: częściowe obejrzenie oznacza dzieło jako oglądane. Wyłączone: status aktualizuje się tylko po ukończeniu całego odcinka.",
    map_err_empty: "Wprowadź mapowanie",
    map_err_format: "Nieprawidłowy format — oczekiwano 'LHS -> RHS'",
    map_err_provider: "Nieznany dostawca; obsługiwane są tylko tmdb / imdb / tvdb",
    map_err_provider_id:
        "Nieprawidłowe ID (tmdb/tvdb numeryczne, imdb zaczyna się od tt)",
    map_err_type: "type musi być tv lub movie",
    map_err_season: "Nieprawidłowy sezon; oczekiwana dodatnia liczba całkowita, np. S4",
    map_err_ep_range:
        "Nieprawidłowy zakres odcinków; użyj S5E106~S5E157 (zamknięty) lub S5E158++ (otwarty); początek nie może być większy niż koniec",
    map_err_subject:
        "Nieprawidłowe ID obiektu Bangumi; oczekiwana dodatnia liczba całkowita",
    map_err_offset:
        "Nieprawidłowe przesunięcie odcinków; oczekiwana liczba całkowita, np. E+59 lub E-3",
    map_err_movie_season: "Film nie może mieć przesunięcia sezonu ani odcinka",
    map_err_duplicate: "Identyczne mapowanie już istnieje",
    sync_refresh: "Odśwież autoryzację",
    sync_refreshing: "Odświeżanie…",
    sync_authorize_opened: "Strona autoryzacji została otwarta — ukończ w przeglądarce",
    sync_auth_valid: "Autoryzacja ważna",
    sync_start_service_first: "Najpierw uruchom usługę",
    sync_refresh_confirm_title: "Odśwież autoryzację",
    sync_refresh_confirm_message:
        "Odświeżyć autoryzację ręcznie teraz? Jeśli bieżący token jest nieważny, strona autoryzacji otworzy się w Twojej przeglądarce.",
    sync_refresh_confirm_ok: "Odśwież",
    sync_test: "Testuj autoryzację",
    sync_test_desc: "Sprawdź, czy bieżące dane uwierzytelniające działają",
    sync_testing: "Testowanie…",
    sync_test_ok: "Autoryzacja działa",
    sync_test_fail:
        "Autoryzacja nie powiodła się — konfiguracja może być nieprawidłowa lub nie jest jeszcze autoryzowana. Naciśnij 'Odśwież autoryzację' w prawym górnym rogu.",
    sync_incomplete:
        "Konfiguracja niekompletna — wypełnij wymagane pola przed testowaniem",

    // Config tab
    page_config: "Konfiguracja",
    cfg_file_title: "Plik konfiguracyjny",
    cfg_backup_title: "Kopia zapasowa i przywracanie",
    cfg_backup_now: "Utwórz kopię teraz",
    cfg_backup_now_desc: "Spakuj bieżącą konfigurację do kopii zip ze znacznikiem czasu",
    cfg_backup_done: "Konfiguracja zapisana",
    cfg_backup_list: "Kopie zapasowe",
    cfg_backup_list_desc: "Przechowuje do 5 kopii — obecnie {count}",
    cfg_backup_empty: "Brak kopii zapasowych",
    cfg_view: "Wyświetl",
    cfg_restore: "Przywróć",
    cfg_delete: "Usuń",
    cfg_import: "Importuj kopię",
    cfg_import_desc: "Importuj i przywróć konfigurację z zewnętrznego pliku zip",
    cfg_restore_done: "Konfiguracja przywrócona",
    cfg_restore_confirm_title: "Przywróć konfigurację",
    cfg_restore_confirm_message:
        "Nadpisać bieżącą konfigurację kopią '{name}'? Tej operacji nie można cofnąć.",
    cfg_restore_progress_title: "Przywracanie konfiguracji",
    cfg_restore_progress_message:
        "Konfiguracja jest zapisywana i stosowana w lokalnej usłudze. Pozostaw aplikację otwartą do zakończenia.",
    cfg_restore_progress_label: "Stosowanie konfiguracji {progress}%",
    cfg_restore_progress_waiting: "Kończenie stosowania konfiguracji…",
    cfg_restore_failed_title: "Przywracanie nie powiodło się",
    cfg_restore_error_ack: "OK",
    cfg_restore_error_read:
        "Nie można odczytać pliku kopii zapasowej. Sprawdź, czy nadal istnieje i jest dostępny.",
    cfg_restore_error_zip:
        "Nie można przetworzyć pliku kopii zapasowej. Wybierz prawidłowy zip z kopią konfiguracji.",
    cfg_restore_error_missing_config:
        "W kopii brakuje zawartości konfiguracji. Wybierz właściwy plik kopii zapasowej.",
    cfg_restore_error_invalid_config:
        "Format konfiguracji w kopii jest nieprawidłowy. Bieżąca konfiguracja nie została nadpisana.",
    cfg_restore_error_write:
        "Nie można zapisać konfiguracji. Sprawdź miejsce na dysku i uprawnienia plików, a następnie spróbuj ponownie.",
    cfg_restore_error_apply:
        "Konfiguracja została zapisana, ale nie można jej zastosować w lokalnej usłudze. Uruchom ponownie aplikację i sprawdź konfigurację.",
    cfg_restore_error_internal:
        "Zadanie przywracania zatrzymało się nieoczekiwanie. Uruchom ponownie aplikację i spróbuj ponownie.",
    cfg_restore_error_generic:
        "Nie można przywrócić konfiguracji. Spróbuj ponownie później.",
    cfg_import_confirm_title: "Importuj i przywróć konfigurację",
    cfg_import_confirm_message:
        "Zaimportować tę kopię i nadpisać bieżącą konfigurację? Tej operacji nie można cofnąć.",
    cfg_delete_confirm_title: "Usuń kopię zapasową",
    cfg_delete_confirm_message: "Usunąć kopię '{name}'?",
    cfg_reset_title: "Resetowanie",
    cfg_reset: "Resetuj do domyślnych",
    cfg_reset_desc: "Przywróć wszystkie ustawienia do wartości domyślnych",
    cfg_reset_done: "Konfiguracja zresetowana do domyślnych",
    cfg_reset_confirm_title: "Resetuj konfigurację",
    cfg_reset_confirm_message:
        "Zresetować do domyślnej konfiguracji? Bieżąca konfiguracja zostanie nadpisana — tej operacji nie można cofnąć.",
    cfg_update_title: "Aktualizacja",
    cfg_update_auto: "Automatycznie sprawdzaj aktualizacje",
    cfg_update_auto_desc:
        "Sprawdzaj nowe wersje na GitHub przy uruchomieniu i wyświetlaj monit w przeglądzie",
    cfg_update_channel: "Kanał aktualizacji",
    cfg_update_channel_desc:
        "Stable śledzi wydania upstream; Nightly śledzi kompilacje rozwojowe, nadal pokazując nowsze stabilne wydania upstream",
    cfg_update_channel_stable: "Stable",
    cfg_update_channel_nightly: "Nightly",
    cfg_update_check: "Sprawdź teraz",
    cfg_update_check_desc: "Sprawdź nowszą wersję na GitHub teraz",
    cfg_update_checking: "Sprawdzanie…",
    cfg_update_check_failed:
        "Nie udało się sprawdzić aktualizacji. Spróbuj ponownie później.",
    cfg_update_available: "Znaleziono nową wersję v{version}",
    cfg_update_latest: "Masz najnowszą wersję v{version}",
    cfg_update_current_ver: "Bieżąca wersja",
    cfg_update_latest_ver: "Najnowsza wersja",
    cfg_update_up_to_date: "Aktualna wersja",
    cfg_update_install: "Pobierz i zainstaluj",

    // Update banner
    ov_update_available: "Dostępna nowa wersja v{version}",
    ov_update_action: "Zainstaluj aktualizację",
    ov_update_dismiss: "Pomiń tę wersję",
    ov_update_downloading: "Pobieranie aktualizacji…",
    ov_update_failed: "Błąd aktualizacji",
    ov_update_rate_limited:
        "Przekroczono limit zapytań GitHub. Spróbuj ponownie później lub zmień węzeł sieci.",
    ov_update_checksum_mismatch:
        "Weryfikacja integralności pakietu nie powiodła się (niezgodność SHA-256). Instalacja anulowana; spróbuj ponownie.",
    ov_update_extracting: "Rozpakowywanie aktualizacji…",
    ov_update_installing: "Instalowanie nowej wersji…",
    ov_update_completed: "Zaktualizowano do {version}",
    ov_update_in_progress: "Aktualizacja już trwa",
    sys_privacy: "Prywatność",
    sys_no_progress: "Wyłącz raportowanie postępu w czasie rzeczywistym",
    sys_no_progress_desc:
        "Podczas odtwarzania brak sygnałów postępu do Emby/Jellyfin; przy wyjściu zgłaszana jest pozycja końcowa, jeśli nie osiągnięto progu ukończenia, w przeciwnym razie element jest oznaczany jako obejrzany",
    sys_brand_logo: "Pokaż obszar marki",
    sys_brand_logo_desc:
        "Ukrywa nazwę marki obok ikony Kiseki na górnym pasku; sama ikona nadal przełącza usługę lokalną",
    sys_brand_name: "Nazwa marki",
    sys_brand_name_desc:
        "Zostaw puste, aby automatycznie użyć wbudowanej zlokalizowanej nazwy",
    sys_app_icon: "Ikona niestandardowa",
    sys_app_icon_desc:
        "Wybierz obraz PNG dla ikony marki w oknie; minimalna rozdzielczość 512x512",
    sys_app_icon_choose: "Wybierz obraz",
    sys_app_icon_reset: "Resetuj",
    sys_app_icon_saved: "Ikona zaktualizowana",
    sys_app_icon_reset_done: "Przywrócono domyślną ikonę",
    sys_app_icon_too_small:
        "Rozdzielczość obrazu jest za niska ({size}); wymagane co najmniej 512x512",
    sys_app_icon_invalid: "Wybierz prawidłowy obraz PNG",
    sys_ui_style: "Styl wizualny",
    sys_ui_style_desc: "Styl marki Kiseki (wszystkie 12 starszych palet nadal dostępne)",
    sys_ui_style_classic: "Obsidian",
    sys_ui_style_charcoal: "Charcoal",
    sys_ui_style_slate: "Slate",
    sys_live_backdrop: "Rozmycie tła na żywo",
    sys_live_backdrop_desc:
        "Po wyłączeniu używa statycznego materiału, aby przewijanie było stabilne; po włączeniu naprawdę rozmywa treść za oknem i wymaga większej wydajności",
    sys_material_blur: "Rozmycie tła",
    sys_material_blur_desc:
        "Dostosuj promień rozmycia materiału; wyższe wartości mocniej rozmywają treść pod oknem",
    sys_center_nav: "Wyśrodkuj pasek boczny",
    sys_center_nav_desc: "Wyśrodkuj pionowo karty paska bocznego jako grupę",

    // Log levels
    log_error: "Error — tylko awarie",
    log_warn: "Warn — stany anomalne",
    log_info: "Info — normalna, codzienna praca",
    log_debug: "Debug — debugowanie",
    log_trace: "Trace — pełna szczegółowość",

    // Logs page
    page_logs: "Dzienniki",
    logs_app: "Dziennik aplikacji",
    logs_mpv: "Dziennik mpv",
    logs_filter: "Filtruj…",
    logs_clear: "Wyczyść",
    logs_clear_confirm: "Na pewno wyczyścić?",
    logs_clearing: "Czyszczenie…",
    logs_clear_failed: "Nie udało się wyczyścić dziennika",
    logs_clear_failed_detail:
        "Nie udało się wyczyścić dziennika: {kind}, etap: {stage}, ścieżka: {path}",
    logs_bottom: "↓ Na dół",
    logs_empty: "Oczekiwanie na dane wyjściowe dziennika…",
    logs_no_mpv:
        "Nie znaleziono dziennika mpv — kliknij 'Wybierz dziennik mpv', aby załadować",
    logs_lines: "wierszy",
    logs_lines_one: "wiersz",
    logs_loading_older: "Ładowanie starszych dzienników…",
    logs_scroll_older: "Przewiń w górę, aby załadować starsze dzienniki",
    logs_open_folder: "Otwórz folder dzienników",
    logs_pick_mpv: "Wybierz dziennik mpv",
    logs_reset_mpv: "Resetuj do domyślnego",
    logs_reset_mpv_title: "Wróć do domyślnego dziennika mpv w folderze dzienników",
    logs_anon: "Anonimowo",
    logs_anon_title:
        "Ukrywa identyfikatory urządzeń, tokeny, IP, identyfikatory użytkowników, adresy URL hostów i nazwy użytkowników Bangumi / Trakt tylko w widoku, wygodne do udostępniania zrzutów ekranu; plik dziennika nie jest zmieniany — cenzurowanie pliku jest nadal kontrolowane przez przełącznik 'Wrażliwy tekst'",

    // About modal
    about_thanks: "Podziękowania",
    about_thanks_desc: "za nieskończoną inspirację",
    about_version_label: "Wersja",

    // Autostart toasts
    autostart_on: "Uruchamianie przy logowaniu włączone",
    autostart_off: "Uruchamianie przy logowaniu wyłączone",

    // Font size options
    font_12: "12px (kompaktowy)",
    font_13: "13px (domyślny)",
    font_14: "14px (wygodny)",
    font_15: "15px (duży)",
    font_16: "16px (bardzo duży)",

    // Download
    page_download: "Pobieranie",
    dl_folder: "Folder pobierania",
    dl_folder_desc: "Pozostaw puste dla systemowego folderu domyślnego",
    dl_browse: "Przeglądaj…",
    dl_placeholder: "",
    dl_path_error: "Ścieżka nie istnieje, sprawdź dane wejściowe",

    // Bangumi duplicate throttle
    sys_bangumi_dup: "Zezwól na zduplikowane oznaczenia",
    sys_bangumi_dup_desc:
        "Po włączeniu ponownie oznacza ten sam odcinek/film za każdym razem, gdy skończysz go oglądać; po wyłączeniu aktywuje deduplikację z ograniczeniem: ten sam wpis jest oznaczany tylko raz w oknie ograniczenia ustawionym poniżej",
    sys_bangumi_dup_throttle: "Czas ograniczenia zduplikowanych oznaczeń (sekundy)",
    sys_bangumi_dup_throttle_desc:
        "Aktywny gdy Zezwól na zduplikowane oznaczenia jest wyłączone: ten sam wpis jest zapisywany co najwyżej raz w ciągu tej liczby sekund; minimum 120 sekund",
    sys_bangumi_dup_throttle_invalid:
        "Ograniczenie musi być między 0 a 2 592 000 sekund (30 dni); poprawiono automatycznie",

    // TMDB
    sys_tmdb: "Integracja TMDB",
    sys_tmdb_key: "Klucz API",
    sys_tmdb_key_desc:
        "Klucz API TMDB do pobierania brakujących metadanych z serwera mediów podczas synchronizacji.",
    sys_tmdb_api_link: "Utwórz klucz API",
    sys_tmdb_key_placeholder: "",

    // ── Brand refresh (v7) — English fallback ────────────────────────────────
    nav_top_overview: "Start",
    nav_top_play: "Play",
    nav_top_sync: "Sync",
    nav_top_logs: "Logs",
    nav_top_prefs: "Prefs",
    sub_player: "Player",
    sub_version_prefer: "Wersja i napisy",
    sub_bangumi: "Bangumi",
    sub_trakt: "Trakt",
    sub_logs_app: "Kiseki Log",
    sub_logs_mpv: "mpv Log",
    sub_prefs_system: "System",
    sub_prefs_network: "Sieć i pobieranie",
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
    ov_home_facade_records_sub: "Po opadnięciu kurtyny ten moment zostaje.",
    ov_home_timeline_lift: "Zobacz Timeline",
    ov_home_curtain_pull: "Pokaż tarczę",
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
    tag_add_duplicate: "Duplikaty są pomijane",
    tag_add_invalid: "Wprowadź prawidłowy wpis",
    tag_add_failed: "Nie udało się zapisać — wpis został zachowany; spróbuj ponownie",
    sync_host_scope_wildcard:
        "„.” oznacza wszystkie serwery i nie można go tu dodać — wybierz powyżej „Wszystkie serwery” albo usuń",
    trakt_queued: "W kolejce: {action} — wykona się po zakończeniu bieżącej zmiany",
    trakt_queued_cancel: "Anuluj kolejkę",
    trakt_queued_dropped: "Anulowano akcję w kolejce: {action}",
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
    sys_nav_layout: "Układ nawigacji",
    sys_nav_layout_desc: "Domyślnie górny pasek lub przełączenie na zwijany pasek boczny",
    sys_nav_layout_topbar: "Górny pasek",
    sys_nav_layout_console: "Pasek boczny",
    sys_platform_columns: "Kolumny platform",
    sys_platform_columns_desc:
        "Domyślnie zwarty układ w linii lub stałe kolumny wyrównane według Bangumi / Trakt",
    sys_platform_columns_compact: "Zwarty",
    sys_platform_columns_equal: "Równe kolumny",
    sys_air_depth: "Głębia powietrza",
    sys_air_depth_desc: "Neutralne podświetlenie u góry i delikatna atmosfera u dołu",
    side_collapse: "Zwiń pasek boczny",
    side_expand: "Rozwiń pasek boczny",
    ov_day_meta: "{date} · {count} elementów",
    ov_day_meta_one: "{date} · {count} element",
    ov_day_count: "{count} elementów",
    ov_day_count_one: "{count} element",
    ov_day_fail_count: "{count} nieudanych",
    ov_day_fail_jump_tip: "Przejdź do dzisiejszych nieudanych zapisów",
    ov_today_digest: "Dzisiaj",
    ov_today_tick_failed: "Synchronizacja nie powiodła się",
    ov_recent_sync_extra_items: "Uzupełniono {count} elementów",
    ov_recent_sync_extra_items_one: "Uzupełniono {count} element",

    // Settings IA & unified proxy
    sub_prefs_appearance: "Wygląd",
    sub_sync_records: "Historia i powiadomienia",
    sub_logs_settings: "Ustawienia dziennika",
    pl_playlist: "Lista odtwarzania",
    app_group_theme: "Motyw i kolory",
    app_group_layout: "Nawigacja i układ",
    app_group_display: "Wyświetlanie i czcionki",
    app_group_motion: "Atmosfera i ruch",
    net_proxy_address: "Adres proxy",
    net_proxy_address_desc:
        "Dotyczy żądań HTTP/HTTPS i mpv. Obsługuje http://, https:// lub host:port (domyślnie http://); SOCKS5 nie jest obsługiwany. Puste pole wyłącza",
    net_proxy_err_scheme:
        "Schemat proxy {scheme}:// nie jest obsługiwany — użyj http:// lub https://",
    net_proxy_err_invalid:
        "Nieprawidłowy adres proxy — wpisz np. 127.0.0.1:7890 lub http://127.0.0.1:7890",
    net_proxy_https_notice:
        "https:// oznacza TLS do samego serwera proxy (lokalne proxy zwykle używają http://), a mpv ma ograniczone wsparcie dla proxy https://",
    net_proxy_legacy_split_notice:
        "Nadal aktywne są starsze osobne wpisy HTTP/HTTPS; naciśnij Enter lub kliknij Ujednolić i zapisz",
    net_proxy_unify_save: "Ujednolić i zapisz",
    net_proxy_legacy_single_notice:
        "Only one legacy proxy field is set: API requests use it only for that protocol, but mpv already uses it for all media (including HTTP and private-network targets, with no bypass). Press Enter or click Unify & Save to apply it to both HTTP and HTTPS",
    sys_silent_start_disabled_desc:
        "Najpierw włącz autostart — cichy start dotyczy tylko logowania; ręczne uruchomienie zawsze pokazuje okno główne",
};
