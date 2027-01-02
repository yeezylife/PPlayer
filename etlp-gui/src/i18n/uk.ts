import { zhCN } from "./zh-CN";

export const uk: typeof zhCN = {
    ...zhCN,
    ov_addr_copy_failed: "Failed to copy local address",
    vp_filter_checking: "Checking…",
    ov_recent_sync: "Остання синхронізація",
    ov_recent_sync_clear: "Очистити",
    ov_recent_sync_clear_failed: "Failed to clear recent sync history",
    ov_recent_sync_empty: "Немає недавньої активності синхронізації",
    ov_recent_sync_completed: "Синхронізація перегляду",
    ov_recent_sync_backfill: "Доповнення історії",
    ov_recent_sync_already: "Вже переглянуто",
    ov_recent_sync_failed: "Помилка синхронізації",
    ov_recent_sync_open_mapping_tip:
        "Відкрити зіставлення ID Bangumi, щоб додати правило",
    ov_recent_sync_search_bangumi: "Шукати {target} на Bangumi",
    ov_recent_sync_open_link_tip: "Відкрити посилання",
    ov_recent_sync_multi_bgm: "{count} записів Bangumi",
    ov_recent_sync_movie: "Фільм",
    ov_recent_sync_backfill_eps: "Доповнено {range}",
    ov_recent_sync_plus_eps: "Доповнено {count} сер.",
    ov_recent_sync_plus_eps_one: "Доповнено {count} сер.",
    sys_notifications: "Сповіщення",
    sys_sync_notify_mode: "Сповіщення про результати синхронізації",
    sys_sync_notify_mode_desc:
        "Визначає, чи показувати системні сповіщення про результати синхронізації Bangumi / Trakt (об’єднуються щонайбільше в одне спливаюче вікно за сеанс)",
    sys_local_playback_history: "Локальна історія відтворення",
    sys_local_playback_history_desc:
        "Зберігати завершене відтворення без результатів синхронізації в локальну історію",
    sys_sync_notify_off: "Вимк.",
    sys_sync_notify_failure_only: "Лише помилки",
    sys_sync_notify_all: "Усі результати",

    // App
    app_name: "Kiseki",

    // Common
    add: "Додати",
    add_placeholder: "Введіть і натисніть Enter, щоб додати",
    open_dir: "Відкрити теку",
    loading: "Завантаження конфігурації…",

    // Overview
    page_overview: "Огляд",
    ov_service: "Локальна служба",
    ov_running: "Працює",
    ov_stopped: "Зупинено",
    ov_port: "Порт",
    ov_port_desc: "Локальна адреса прослуховування",
    ov_uptime: "Час роботи",
    ov_uptime_desc: "Від запуску служби",
    ov_address: "Адреса",
    ov_address_desc: "Лише localhost",
    ov_config: "Налаштування",
    ov_config_file: "Файл конфігурації",
    ov_config_file_desc: "Переглянути або відкрити в зовнішньому редакторі",
    ov_edit_config: "Редагувати конфігурацію",
    ov_restart: "Перезапустити службу",
    ov_restart_desc:
        "Зупинити службу, звільнити ресурси та перезапустити з найновішою конфігурацією",
    ov_about: "Про програму",
    ov_about_desc: "Відомості про версію та подяки open source",
    ov_view: "Переглянути",
    ov_start: "Запустити",
    ov_stop: "Зупинити",

    // Toasts
    toast_started: "Службу запущено на порту {port}",
    toast_stopped: "Службу зупинено",
    toast_restarted: "Службу перезапущено на порту {port}",
    toast_start_failed: "Не вдалося запустити службу",
    toast_stop_failed: "Не вдалося зупинити службу",
    toast_restart_failed: "Не вдалося перезапустити службу",
    toast_open_failed: "Не вдалося відкрити",
    sync_not_configured: "Ще не налаштовано — спершу заповніть поля",

    // Player
    page_player: "Програвач",
    pl_type: "Тип програвача",
    pl_type_desc: "Виберіть локальний медіапрогравач",
    pl_startup: "Параметри запуску",
    pl_fullscreen: "На весь екран",
    pl_fullscreen_desc: "Запускати програвач у повноекранному режимі",
    pl_mute: "Запуск без звуку",
    pl_mute_desc: "Запускати без звуку (mpv --mute=yes)",
    pl_pretty_title: "Гарний заголовок",
    pl_pretty_title_desc: "Додавати ім'я сервера на початок заголовка вікна програвача",
    pl_kill_start: "Завершувати під час запуску",
    pl_kill_start_desc: "Завершувати наявні процеси програвача під час запуску",
    pl_path: "Шлях до програвача",
    pl_path_desc:
        "Необов'язково — залиште порожнім, щоб використати програвач із системного PATH",
    pl_browse: "Огляд…",
    pl_path_error: "Шлях не знайдено — перевірте введене",
    pl_progress_support:
        "Звіт про прогрес: mpv / IINA повністю підтримуються — оновлення в реальному часі під час відтворення, запис позиції відновлення при виході, позначення як переглянуте, синхронізація з Trakt / Bangumi та відстеження за епізодами. Інші програвачі записують лише кінцеву позицію та синхронізуються при виході, без звіту в реальному часі; VLC відтворює весь сезон поспіль, MPC і dandanplay — для одного епізоду, а зчитування позиції в PotPlayer працює лише на Windows",
    pl_playback: "Відтворення та позначення",
    pl_completion_percent: "Поріг завершення (%)",
    pl_completion_percent_desc:
        "Позначати як переглянуте й синхронізувати з Bangumi / Trakt, коли прогрес перегляду досягне цього відсотка або перевищить його; нижче позиція зберігається для продовження (типово 90%, діапазон 1–100).",
    pl_completion_percent_invalid: "Поріг завершення має бути від 1 до 100",
    pl_resume_rewind_sec: "Відкат під час продовження (с)",
    pl_resume_rewind_sec_desc:
        "Секунди відкату під час збереження незавершеної позиції продовження; 0 зберігає точну позицію зупинки (типово 2, діапазон 0–60).",
    pl_resume_rewind_sec_invalid:
        "Відкат під час продовження має бути від 0 до 60 секунд",
    pl_chapters_priority: "Вставлення розділів із хмари (mpv)",
    pl_chapters_priority_desc:
        "Керує вставленням у mpv позначок вступу, титрів і розділів Emby/Jellyfin: зберігати вбудовані розділи й вставляти лише за їх відсутності (типово), завжди перезаписувати хмарними розділами або вимкнути.",
    pl_chapters_priority_fallback: "Спочатку вбудовані (запасний варіант)",
    pl_chapters_priority_override: "Спочатку хмара (перезаписати)",
    pl_chapters_priority_off: "Вимк.",

    // Version prefer
    page_vp: "Перевага версії",
    vp_priority: "Порядок пріоритету версій",
    vp_keywords: "Мітки версій",
    vp_keywords_desc:
        "Якщо для одного епізоду існує кілька файлів, перемагає той, чий шлях відповідає мітці вище в списку. Приклад: «TeamX → GroupA → StreamB» — якщо всі три версії доступні, вибирається TeamX; інакше GroupA; і так далі",
    vp_keywords_placeholder: "напр. TeamX, GroupA, StreamB",
    vp_playlist: "Застосувати до списку відтворення",
    vp_playlist_desc:
        "Використовувати пріоритет версії під час створення списку відтворення",
    vp_subtitle: "Перевага субтитрів",
    vp_sub_priority: "Пріоритет субтитрів",
    vp_sub_priority_desc: "Зіставляти ключові слова доріжок субтитрів за порядком",
    vp_sub_priority_placeholder: "напр. Спрощена, CHS",
    vp_sub_extract: "Витяг субтитрів між версіями",
    vp_sub_extract_desc:
        "Витягувати субтитри з інших версій, коли в поточній їх не знайдено",
    vp_sub_extract_placeholder: "напр. CHS, Спрощена",
    vp_limits: "Обмеження списку відтворення",
    vp_max_eps: "Макс. епізодів за сеанс",
    vp_max_eps_desc:
        "Епізоди обрізаються після досягнення цього ліміту; 0 або порожнє означає без обмежень (рекомендовано: 10–100)",
    vp_filter: "Відбиток версії",
    vp_filter_desc:
        "Витягує характеристики версії зі шляху поточного файлу відтворення як «відбиток». До плейлисту додаються лише епізоди, шляхи яких містять точно такий самий набір характеристик, фіксуючи весь сезон на одній версії. Приклад: якщо регекс відповідає «TeamX» і «1080p» у поточному файлі, включаються лише епізоди, що містять обидва слова (порожньо = без фільтру)",
    vp_filter_placeholder: "напр. |TeamX|1080p|CHS",
    vp_filter_valid: "Дійсний регулярний вираз",
    vp_filter_invalid: "Недійсний регулярний вираз",

    // Network
    page_network: "Мережа",
    net_proxy_http: "HTTP проксі",
    net_proxy_https: "HTTPS проксі",
    net_proxy_socks5: "SOCKS5 проксі",
    net_proxy_desc:
        "Лише host:port; вставте повний URL для автовизначення схеми; залиште порожнім щоб вимкнути",
    net_proxy_https_desc:
        "Використовується для зашифрованих (HTTPS) з'єднань; якщо порожньо, повертається до HTTP-проксі; той самий формат, що й HTTP",
    net_proxy_socks5_desc:
        "Проксує весь трафік протоколів; ідеально для мереж без HTTP-тунелю; залиште порожнім для вимкнення",
    net_proxy_enabled: "Увімкнути проксі",
    net_proxy_enabled_desc:
        "Коли вимкнено, URL зберігається, але всі підключення прямі; приватні IP (192.168.x, 10.x тощо) завжди автоматично обходять проксі",
    net_skip_tls: "Пропускати перевірку TLS",
    net_skip_tls_desc: "Для самопідписаних медіасерверів — небезпечно",
    net_redirect: "Виявлення перенаправлень",
    net_redirect_hosts: "Хости для перевірки перенаправлень",
    net_redirect_hosts_desc:
        "URL потоків цих хостів перевіряються на перенаправлення 30x перед передаванням програвачу (типово порожнє)",

    // System
    page_system: "Система",
    sys_appearance: "Оформлення",
    sys_theme: "Тема",
    sys_theme_desc: "Світла, темна або за системою",
    sys_lang: "Мова",
    sys_lang_desc: "Мова інтерфейсу",
    sys_theme_system: "Системна",
    sys_theme_light: "Світла",
    sys_theme_dark: "Темна",
    sys_lang_system: "Системна",
    sys_display: "Дисплей",
    sys_font_size: "Розмір шрифту",
    sys_font_size_desc: "Налаштувати розмір тексту інтерфейсу",
    sys_zoom: "Масштаб інтерфейсу",
    sys_zoom_desc:
        "Загальне масштабування HiDPI / високої роздільності — поточний DPR: {dpr}",
    sys_font: "Шрифт інтерфейсу",
    sys_font_desc: "Виберіть шрифт інтерфейсу",
    sys_font_default: "Типовий (system-ui)",
    sys_startup: "Запуск",
    sys_autostart: "Запускати під час входу",
    sys_autostart_desc: "Автоматично запускати застосунок після входу в систему",
    sys_silent_start: "Тихий запуск",
    sys_silent_start_desc:
        "Ховати в трей лише під час автозапуску; при ручному запуску головне вікно завжди відкривається",
    sys_service: "Local Service",
    sys_listen_port: "Listen Port",
    sys_listen_port_desc:
        "Port used by the browser userscript to reach the local service. Changing it restarts the service automatically and must match the userscript port.",
    sys_listen_port_invalid: "Port must be between 1 and 65535; corrected automatically",
    sys_logs_title: "Журнали",
    sys_log_level: "Рівень журналу",
    sys_log_level_desc:
        "Встановіть Debug для докладнішого виводу під час усунення несправностей",
    sys_log_max_size: "Макс. розмір журналу (МБ)",
    sys_log_max_size_desc:
        "Переходити до нового файлу, коли поточний перевищує цей розмір (20–200 МБ)",
    sys_log_max_size_capped: "Обмежено максимумом у 200 МБ",
    sys_log_max_size_floored: "Підвищено до мінімуму у 20 МБ",
    sys_log_max_files: "Макс. файлів журналу",
    sys_log_max_files_desc:
        "Кількість ротованих файлів журналу для зберігання (1–14); найстаріший видаляється",
    sys_log_max_files_capped: "Обмежено максимумом у 14 файлів",
    sys_log_mask: "Маскувати конфіденційні токени",
    sys_log_mask_desc: "Замінювати конфіденційний текст у журналах заповнювачами",
    sys_cache: "Кеш",
    sys_cache_size: "Поточний розмір кешу",
    sys_cache_size_desc:
        "Простір на диску, який використовують журнали та інший кеш під час виконання",
    sys_cache_clear: "Очистити кеш",
    sys_cache_clear_desc: "Спорожнити файли журналу, щоб звільнити місце на диску",
    cache_confirm_title: "Очистити кеш",
    cache_confirm_message:
        "Перед очищенням кешу службу потрібно зупинити, інакше журнали, які записуються, можуть стати неузгодженими. Підтверджуєте, що службу зупинено, і продовжуєте?",
    cache_confirm_ok: "Очистити",
    cache_confirm_cancel: "Скасувати",
    cache_stop_first: "Зупиніть службу перед очищенням кешу",
    cache_cleared: "Кеш очищено, звільнено {size}",
    sys_general: "Загальні",
    sys_about: "Про програму",
    sys_about_desc: "Відомості про версію та подяки open source",
    sys_download: "Завантаження",
    sys_speed_limit: "Обмеження швидкості (МіБ/с)",
    sys_speed_limit_desc:
        "Обмежує пропускну здатність, що використовується завантаженнями та кешем попереднього завантаження (МіБ/с); 0 = без обмежень",
    sys_download_note:
        "Попереднє завантаження та режим завантаження запускаються командами користувацького скрипту браузера, а не перемикаються тут: «кешувати під час відтворення» у скрипті — це попереднє завантаження, а «лише завантажити» — режим завантаження; режим завантаження також вимагає, щоб обліковий запис вашого медіасервера дозволяв завантаження ресурсів",
    sys_trakt: "Скроблінг Trakt.tv",
    sys_trakt_sync_note:
        "Коли відтворення завершується, ваш перегляд автоматично синхронізується з Trakt: досягнення приблизно 80 % або більше позначає епізод як переглянутий, нижче — залишається непозначеним; інші епізоди того самого сезону, які ви вже завершили на медіасервері, також позначаються, без дублювання вже наявних. Нижче 80 % ваша позиція запам'ятовується, щоб продовжити пізніше, а наступний епізод з'являється в «Продовжити перегляд»; повторний перегляд того самого епізоду записує його знову — чи дозволено короткий інтервал, керує перемикач «дозволити дублікати» нижче.",
    sys_trakt_enabled: "Увімкнути синхронізацію Trakt",
    sys_trakt_enabled_desc: "Якщо вимкнено, дані перегляду не синхронізуються з Trakt",
    sys_trakt_setup_copy_failed: "Не вдалося скопіювати — виділіть і скопіюйте вручну",
    sys_trakt_id: "Client ID",
    sys_trakt_id_desc:
        "Необовʼязково: залиште порожнім, щоб використати вбудований вхід Kiseki; заповнюйте лише для власного застосунку Trakt",
    sys_trakt_id_placeholder: "Необовʼязково: Client ID вашого застосунку Trakt",
    sys_trakt_secret: "Client Secret",
    sys_trakt_secret_desc:
        "Необовʼязково: лише для вашого власного конфіденційного застосунку Trakt; залиште порожнім для входу за кодом пристрою без ключа",
    sys_trakt_secret_placeholder: "Необовʼязково: Client Secret вашого застосунку",
    sys_trakt_host: "Увімкнути хост",
    sys_trakt_host_desc:
        "Ключові слова хостів через кому, залиште порожнім щоб вимкнути；напр. emby.local, 192.168.1",
    sys_trakt_host_placeholder: "напр. localhost, 192.168., emby.example.com",
    sys_trakt_dup: "Дозволити повторне позначення",
    sys_trakt_dup_desc:
        "Якщо увімкнено, кожне завершення повторно позначає той самий епізод/фільм; якщо вимкнено, застосовується дедуплікація з обмеженням: той самий елемент, завершений знову в межах заданого нижче вікна обмеження, позначається лише раз (дозаписані ранніші епізоди завжди дедуплікуються)",
    sys_trakt_dup_throttle: "Обмеження повторного позначення (секунди)",
    sys_trakt_dup_throttle_desc:
        "Діє, коли «Дозволити повторне позначення» вимкнено: той самий елемент, завершений знову протягом цієї кількості секунд, записується лише раз. Мінімум 120 с",
    sys_trakt_dup_throttle_invalid:
        "Обмеження має бути від 0 до 2 592 000 секунд (30 днів); виправлено автоматично",
    sys_bangumi: "Відстеження Bangumi.tv",
    sys_bangumi_sync_note:
        "Коли відтворення завершується, ваш перегляд автоматично синхронізується з Bangumi: досягнення ≥ 80 % позначає поточний епізод як переглянутий, нижче — не позначається; інші епізоди того самого сезону, вже завершені на медіасервері, також додаються без дублювання. Якщо нічого не потрібно позначати (< 80 % і немає історії), твір встановлюється в стан «дивлюся» лише якщо ефективний час перегляду ≥ 20 секунд, інакше — пропускається, щоб уникнути випадкових записів.",
    sys_bangumi_enabled: "Увімкнути синхронізацію Bangumi",
    sys_bangumi_enabled_desc:
        "Якщо вимкнено, дані перегляду не синхронізуються з Bangumi",
    sys_bangumi_host: "Увімкнути хост",
    sys_bangumi_host_desc:
        "Ключові слова хостів через кому, залиште порожнім щоб вимкнути；напр. emby.local, 192.168.1",
    sys_bangumi_host_placeholder: "напр. localhost, 192.168., emby.example.com",
    sys_bangumi_user: "Ім'я користувача / UID",
    sys_bangumi_user_desc: "Ім'я користувача bgm.tv або цифри в bgm.tv/user/123456",
    sys_bangumi_user_placeholder: "напр. 123456",
    sys_bangumi_token: "Токен доступу",
    sys_bangumi_token_desc:
        "Створюється на next.bgm.tv/demo/access-token — залиште порожнім, щоб вимкнути",
    sys_bangumi_token_placeholder: "Залиште порожнім, щоб вимкнути Bangumi",
    sys_bangumi_private: "Приватна колекція",
    sys_bangumi_private_desc:
        "Приховувати щойно синхронізовані записи з вашого публічного профілю",
    sys_bangumi_genres: "Фільтр жанрів",
    sys_bangumi_genres_desc:
        "Регулярний вираз, що зіставляється з жанрами серіалу; синхронізуються лише відповідні серіали",
    sys_bangumi_genres_placeholder: "动画|anime",
    sys_bangumi_map: "Зіставлення ID",
    sys_bangumi_map_desc:
        "Закріпити серіал або фільм tmdb/imdb/tvdb за точним об'єктом Bangumi; має найвищий пріоритет. Три формати сезону: цілий сезон (S4), закритий діапазон епізодів (S5E1~S5E50, лише епізоди 1–50), відкритий діапазон (S5E51++, з епізоду 51 і далі). E±N праворуч зміщує локальний індекс епізоду до порядкового номера Bangumi. Приклади: tmdb:10000|type:tv|S4 -> bgm:20000|E+59; tmdb:10000|type:tv|S5E1~S5E50 -> bgm:20001; tmdb:10000|type:tv|S5E51++ -> bgm:20002; tmdb:10001|type:movie -> bgm:30000. Без type виводиться із сезону (наявність сезону означає TV, інакше фільм)",
    map_placeholder: "tmdb:10000|type:tv|S4 -> bgm:20000|E+59",
    map_check: "Перевірити й додати",
    map_remove: "Видалити",
    map_copy: "Копіювати",
    map_group_add: "Нова група",
    map_group_name_placeholder: "Назва групи",
    map_group_add_confirm: "Створити",
    map_group_delete: "Видалити групу",
    map_group_delete_confirm: "Видалити групу «{name}» та всі її записи?",
    map_item_delete_title: "Видалити запис",
    map_item_delete_confirm: "Видалити цей запис?\n{entry}",
    map_group_default_label: "За замовчуванням",
    map_export: "Експортувати",
    map_export_done: "Зіставлення експортовано",
    map_import: "Імпортувати",
    map_import_prefer: "Пріоритет імпорту (перезапис локальних конфліктів)",
    map_import_done: "Імпорт завершено: додано {added}, замінено {replaced}",
    map_import_url: "Імпортувати з URL",
    map_import_url_placeholder: "https://example.com/bangumi_map.json",
    map_import_url_confirm: "Імпортувати",
    cfg_backup_busy: "Резервне копіювання…",
    cfg_write_in_progress: "Інша зміна налаштувань ще зберігається — спробуйте за мить",
    cfg_importing: "Імпортування…",
    bgm_auto_mark_subject_watched: "Автопозначення як переглянуто",
    bgm_auto_mark_subject_watched_desc:
        "Автоматично позначати весь запис як переглянутий, коли всі його основні епізоди позначено як переглянуті",
    bgm_history_follow_media_server: "Історія слідує за медіасервером",
    bgm_history_follow_media_server_desc:
        "Коли сезон медіасервера відповідає кільком колекціям Bangumi, також заповнюються попередні колекції, позначені сервером як переглянуті. Якщо вимкнено, заповнюється лише колекція поточного епізоду.",
    bgm_date_preference: "Дата виходу для зіставлення епізодів",
    bgm_date_preference_desc:
        "Джерело дати виходу для точного зіставлення епізодів, коли сезони медіасервера відрізняються від колекцій Bangumi (розділені арки, фільми або довгі безперервні серіали). Вибір TMDB виправляє неправильні номери епізодів через помилки локальних метаданих.",
    bgm_date_preference_emby: "Медіасервер (типово)",
    bgm_date_preference_tmdb: "TMDB",
    bgm_mark_watching: "Позначити як «переглядаю»",
    bgm_mark_watching_desc:
        "Увімкнено: часткове перегляд позначає серіал як переглядаю. Вимкнено: статус оновлюється лише після перегляду повного епізоду.",
    map_err_empty: "Введіть зіставлення",
    map_err_format: "Неправильний формат — очікується «LHS -> RHS»",
    map_err_provider: "Невідоме джерело; підтримуються лише tmdb / imdb / tvdb",
    map_err_provider_id: "Неправильний ID (tmdb/tvdb числовий, imdb починається з tt)",
    map_err_type: "type має бути tv або movie",
    map_err_season: "Неправильний сезон; очікується додатне ціле число, як-от S4",
    map_err_ep_range:
        "Неправильний діапазон епізодів; використовуйте S5E106~S5E157 (закритий) або S5E158++ (відкритий); початок не може перевищувати кінець",
    map_err_subject: "Неправильний ID об'єкта Bangumi; очікується додатне ціле число",
    map_err_offset:
        "Неправильний зсув епізодів; очікується ціле число, як-от E+59 або E-3",
    map_err_movie_season: "Фільм не може мати зсуву сезону чи епізоду",
    map_err_duplicate: "Ідентичне зіставлення вже існує",
    sync_refresh: "Оновити авторизацію",
    sync_refreshing: "Оновлення…",
    sync_authorize_opened: "Сторінку авторизації відкрито — завершіть її у браузері",
    sync_auth_valid: "Авторизація дійсна",
    sync_start_service_first: "Спершу запустіть службу",
    sync_refresh_confirm_title: "Оновити авторизацію",
    sync_refresh_confirm_message:
        "Оновити авторизацію вручну зараз? Якщо поточний токен недійсний, сторінка авторизації відкриється у вашому браузері.",
    sync_refresh_confirm_ok: "Оновити",
    sync_test: "Перевірити авторизацію",
    sync_test_desc: "Перевірити, чи працюють поточні облікові дані",
    sync_testing: "Перевірка…",
    sync_test_ok: "Авторизація працює",
    sync_test_fail:
        "Помилка авторизації — конфігурація може бути неправильною або ще не авторизована. Натисніть «Оновити авторизацію» у верхньому правому куті.",
    sync_incomplete: "Конфігурація неповна — заповніть обов'язкові поля перед перевіркою",

    // Config tab (config file + backup / restore / reset / update)
    page_config: "Конфігурація",
    cfg_file_title: "Файл конфігурації",
    cfg_backup_title: "Резервне копіювання та відновлення",
    cfg_backup_now: "Створити копію зараз",
    cfg_backup_now_desc: "Запакувати поточну конфігурацію в zip-копію з міткою часу",
    cfg_backup_done: "Конфігурацію збережено",
    cfg_backup_list: "Резервні копії",
    cfg_backup_list_desc: "Зберігається до 5 копій — зараз {count}",
    cfg_backup_empty: "Резервних копій ще немає",
    cfg_view: "Переглянути",
    cfg_restore: "Відновити",
    cfg_delete: "Видалити",
    cfg_import: "Імпортувати копію",
    cfg_import_desc: "Імпортувати та відновити конфігурацію із зовнішнього zip-файлу",
    cfg_restore_done: "Конфігурацію відновлено",
    cfg_restore_confirm_title: "Відновити конфігурацію",
    cfg_restore_confirm_message:
        "Перезаписати поточну конфігурацію копією «{name}»? Це не можна скасувати.",
    cfg_restore_progress_title: "Відновлення конфігурації",
    cfg_restore_progress_message:
        "Конфігурація записується й застосовується до локальної служби. Не закривайте застосунок до завершення.",
    cfg_restore_progress_label: "Застосування конфігурації {progress}%",
    cfg_restore_progress_waiting: "Завершення застосування конфігурації…",
    cfg_restore_failed_title: "Помилка відновлення",
    cfg_restore_error_ack: "ОК",
    cfg_restore_error_read:
        "Не вдалося прочитати файл резервної копії. Перевірте, чи він досі існує й доступний.",
    cfg_restore_error_zip:
        "Не вдалося розібрати файл резервної копії. Виберіть дійсний zip із резервною копією конфігурації.",
    cfg_restore_error_missing_config:
        "У резервній копії немає вмісту конфігурації. Виберіть правильний файл резервної копії.",
    cfg_restore_error_invalid_config:
        "Формат конфігурації в резервній копії недійсний. Поточну конфігурацію не перезаписано.",
    cfg_restore_error_write:
        "Не вдалося записати конфігурацію. Перевірте місце на диску й права доступу до файлів, потім спробуйте ще раз.",
    cfg_restore_error_apply:
        "Конфігурацію записано, але не вдалося застосувати її до локальної служби. Перезапустіть застосунок і перевірте конфігурацію.",
    cfg_restore_error_internal:
        "Завдання відновлення несподівано зупинилося. Перезапустіть застосунок і спробуйте ще раз.",
    cfg_restore_error_generic: "Не вдалося відновити конфігурацію. Спробуйте пізніше.",
    cfg_import_confirm_title: "Імпортувати та відновити конфігурацію",
    cfg_import_confirm_message:
        "Імпортувати цю копію та перезаписати поточну конфігурацію? Це не можна скасувати.",
    cfg_delete_confirm_title: "Видалити резервну копію",
    cfg_delete_confirm_message: "Видалити копію «{name}»?",
    cfg_reset_title: "Скидання",
    cfg_reset: "Скинути до типових",
    cfg_reset_desc: "Відновити всі налаштування до типових значень",
    cfg_reset_done: "Конфігурацію скинуто до типових",
    cfg_reset_confirm_title: "Скинути конфігурацію",
    cfg_reset_confirm_message:
        "Скинути до типової конфігурації? Поточну конфігурацію буде перезаписано — це не можна скасувати.",
    cfg_update_title: "Оновлення",
    cfg_update_auto: "Автоматично перевіряти оновлення",
    cfg_update_auto_desc:
        "Перевіряти нові випуски на GitHub під час запуску та показувати підказку в огляді",
    cfg_update_channel: "Канал оновлень",
    cfg_update_channel_desc:
        "Stable відстежує релізи upstream; Nightly відстежує збірки розробки, і далі показуючи новіші стабільні релізи upstream",
    cfg_update_channel_stable: "Stable",
    cfg_update_channel_nightly: "Nightly",
    cfg_update_check: "Перевірити зараз",
    cfg_update_check_desc: "Перевірити новішу версію на GitHub прямо зараз",
    cfg_update_checking: "Перевірка…",
    cfg_update_check_failed: "Не вдалося перевірити оновлення. Спробуйте ще раз пізніше.",
    cfg_update_available: "Знайдено нову версію v{version}",
    cfg_update_latest: "У вас найновіша версія v{version}",
    cfg_update_current_ver: "Поточна версія",
    cfg_update_latest_ver: "Остання версія",
    cfg_update_up_to_date: "Актуальна версія",
    cfg_update_install: "Завантажити та встановити",

    // Update banner (overview)
    ov_update_available: "Доступна нова версія v{version}",
    ov_update_action: "Встановити оновлення",
    ov_update_dismiss: "Пропустити цю версію",
    ov_update_downloading: "Завантаження оновлення…",
    ov_update_failed: "Помилка оновлення",
    ov_update_rate_limited:
        "Досягнуто ліміт запитів GitHub. Спробуйте пізніше або змініть мережевий вузол.",
    ov_update_checksum_mismatch:
        "Помилка перевірки цілісності пакета (невідповідність SHA-256). Встановлення скасовано; спробуйте ще раз.",
    ov_update_extracting: "Розпакування оновлення…",
    ov_update_installing: "Встановлення нової версії…",
    ov_update_completed: "Оновлено до {version}",
    ov_update_in_progress: "Оновлення вже виконується",
    sys_privacy: "Конфіденційність",
    sys_no_progress: "Вимкнути звіт про прогрес у реальному часі",
    sys_no_progress_desc:
        "Під час відтворення прогрес-оновлення не надсилаються до Emby/Jellyfin; під час виходу звітується кінцева позиція, якщо не досягнуто порогу завершення, інакше елемент позначається як переглянутий",
    sys_brand_logo: "Показувати область бренду",
    sys_brand_logo_desc:
        "Приховує назву бренду поруч зі значком Kiseki у верхній панелі; сам значок залишається кнопкою локального сервісу",
    sys_brand_name: "Назва бренду",
    sys_brand_name_desc:
        "Залиште порожнім, щоб автоматично використовувати вбудовану локалізовану назву",
    sys_app_icon: "Власна піктограма",
    sys_app_icon_desc:
        "Виберіть PNG-зображення для піктограми бренду у вікні; мінімальна роздільність 512x512",
    sys_app_icon_choose: "Вибрати зображення",
    sys_app_icon_reset: "Скинути",
    sys_app_icon_saved: "Піктограму оновлено",
    sys_app_icon_reset_done: "Типову піктограму відновлено",
    sys_app_icon_too_small:
        "Роздільність зображення замала ({size}); потрібно щонайменше 512x512",
    sys_app_icon_invalid: "Виберіть коректне PNG-зображення",
    sys_ui_style: "Візуальний стиль",
    sys_ui_style_desc: "Фірмовий стиль Kiseki (усі 12 старих палітр і далі доступні)",
    sys_ui_style_classic: "Obsidian",
    sys_ui_style_charcoal: "Charcoal",
    sys_ui_style_slate: "Slate",
    sys_live_backdrop: "Розмиття фону в реальному часі",
    sys_live_backdrop_desc:
        "Коли вимкнено, використовується статичний матеріал для стабільного прокручування; коли ввімкнено, вміст за вікном справді розмивається й потребує вищої продуктивності",
    sys_material_blur: "Розмиття фону",
    sys_material_blur_desc:
        "Налаштуйте радіус розмиття матеріалу; більші значення сильніше розмивають вміст під вікном",
    sys_center_nav: "Центрувати бічну панель",
    sys_center_nav_desc: "Центрувати вкладки бічної панелі по вертикалі як групу",

    // Log levels
    log_error: "Error — лише збої",
    log_warn: "Warn — аномальні стани",
    log_info: "Info — типове, щоденна робота",
    log_debug: "Debug — усунення несправностей",
    log_trace: "Trace — повна деталізація",

    // Logs page
    page_logs: "Журнали",
    logs_app: "Журнал застосунку",
    logs_mpv: "Журнал mpv",
    logs_filter: "Фільтрувати…",
    logs_clear: "Очистити",
    logs_clear_confirm: "Точно очистити?",
    logs_clearing: "Очищення…",
    logs_clear_failed: "Не вдалося очистити журнал",
    logs_clear_failed_detail:
        "Не вдалося очистити журнал: {kind}, етап: {stage}, шлях: {path}",
    logs_bottom: "↓ Униз",
    logs_empty: "Очікування виводу журналу…",
    logs_no_mpv:
        "Журнал mpv не знайдено — натисніть «Вибрати журнал mpv», щоб завантажити",
    logs_lines: "рядків",
    logs_lines_one: "рядок",
    logs_loading_older: "Завантаження старіших журналів…",
    logs_scroll_older: "Прокрутіть угору, щоб завантажити старіші журнали",
    logs_open_folder: "Відкрити теку журналів",
    logs_pick_mpv: "Вибрати журнал mpv",
    logs_reset_mpv: "Скинути до типового",
    logs_reset_mpv_title: "Повернутися до типового журналу mpv у теці журналів",
    logs_anon: "Анонімно",
    logs_anon_title:
        "Приховувати ID пристрою, токени, IP, ID користувача, хост URL та імена користувачів Bangumi / Trakt лише у перегляді, зручно для поширення знімків екрана; файл журналу не змінюється — цензурування файлу й надалі підпорядковується перемикачу «Конфіденційний текст»",

    // About modal
    about_thanks: "Подяки",
    about_thanks_desc: "за нескінченне натхнення",
    about_version_label: "Версія",

    // Autostart toasts
    autostart_on: "Запуск під час входу увімкнено",
    autostart_off: "Запуск під час входу вимкнено",

    // Font size options
    font_12: "12px (компактний)",
    font_13: "13px (типовий)",
    font_14: "14px (комфортний)",
    font_15: "15px (великий)",
    font_16: "16px (дуже великий)",

    // Download
    page_download: "Завантаження",
    dl_folder: "Тека завантажень",
    dl_folder_desc: "Залиште порожнім для типової теки системи",
    dl_browse: "Огляд…",
    dl_placeholder: "",
    dl_path_error: "Шлях не існує, перевірте введені дані",

    // Bangumi duplicate throttle
    sys_bangumi_dup: "Дозволити дублікати позначок",
    sys_bangumi_dup_desc:
        "Коли увімкнено, повторно позначає той самий епізод/фільм кожного разу, коли ви закінчуєте його дивитися; коли вимкнено, активується дедублікація з обмеженням: той самий запис позначається лише один раз у межах вікна обмеження, встановленого нижче",
    sys_bangumi_dup_throttle: "Час обмеження дублікатів позначок (секунди)",
    sys_bangumi_dup_throttle_desc:
        "Активно коли Дозволити дублікати позначок вимкнено: той самий запис фіксується щонайбільше один раз протягом цієї кількості секунд; мінімум 120 секунд",
    sys_bangumi_dup_throttle_invalid:
        "Обмеження має бути від 0 до 2 592 000 секунд (30 днів); виправлено автоматично",

    // TMDB
    sys_tmdb: "Інтеграція TMDB",
    sys_tmdb_key: "Ключ API",
    sys_tmdb_key_desc:
        "Ключ API TMDB для отримання метаданих, яких не вистачає на медіасервері, під час синхронізації.",
    sys_tmdb_api_link: "Створити ключ API",
    sys_tmdb_key_placeholder: "",

    // ── Brand refresh (v7) — English fallback ────────────────────────────────
    nav_top_overview: "Головна",
    nav_top_play: "Play",
    nav_top_sync: "Sync",
    nav_top_logs: "Logs",
    nav_top_prefs: "Prefs",
    sub_player: "Player",
    sub_version_prefer: "Версія та субтитри",
    sub_bangumi: "Bangumi",
    sub_trakt: "Trakt",
    sub_logs_app: "Kiseki Log",
    sub_logs_mpv: "mpv Log",
    sub_prefs_system: "Система",
    sub_prefs_network: "Мережа та завантаження",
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
    ov_home_facade_records_sub: "Після завіси ця мить залишається.",
    ov_home_timeline_lift: "Відкрити Timeline",
    ov_home_curtain_pull: "Показати циферблат",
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
    tag_add_duplicate: "Дублікати пропускаються",
    tag_add_invalid: "Введіть коректний запис",
    tag_add_failed: "Не вдалося зберегти — введення збережено; спробуйте ще раз",
    sync_host_scope_wildcard:
        "«.» означає всі сервери й не може бути додана тут — виберіть «Усі сервери» вище або видаліть її",
    trakt_queued: "У черзі: {action} — виконається після завершення поточної зміни",
    trakt_queued_cancel: "Скасувати чергу",
    trakt_queued_dropped: "Дію в черзі скасовано: {action}",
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
    sys_nav_layout: "Розташування навігації",
    sys_nav_layout_desc: "Верхня панель за замовчуванням або згортувана бічна панель",
    sys_nav_layout_topbar: "Верхня панель",
    sys_nav_layout_console: "Бічна панель",
    sys_platform_columns: "Колонки платформ",
    sys_platform_columns_desc:
        "За замовчуванням компактний потік у рядку або фіксовані колонки з вирівнюванням за Bangumi / Trakt",
    sys_platform_columns_compact: "Компактний",
    sys_platform_columns_equal: "Рівні колонки",
    sys_air_depth: "Глибина повітря",
    sys_air_depth_desc: "Нейтральний верхній блиск і ледь помітна нижня атмосфера",
    side_collapse: "Згорнути бічну панель",
    side_expand: "Розгорнути бічну панель",
    ov_day_meta: "{date} · {count} елементів",
    ov_day_meta_one: "{date} · {count} елемент",
    ov_day_count: "{count} елементів",
    ov_day_count_one: "{count} елемент",
    ov_day_fail_count: "{count} з помилкою",
    ov_day_fail_jump_tip: "Перейти до сьогоднішніх невдалих записів",
    ov_today_digest: "Сьогодні",
    ov_today_tick_failed: "Синхронізація не вдалася",
    ov_recent_sync_extra_items: "Доповнено {count} елементів",
    ov_recent_sync_extra_items_one: "Доповнено {count} елемент",

    // Settings IA & unified proxy
    sub_prefs_appearance: "Зовнішній вигляд",
    sub_sync_records: "Історія та сповіщення",
    sub_logs_settings: "Налаштування журналу",
    pl_playlist: "Плейлист",
    app_group_theme: "Тема та кольори",
    app_group_layout: "Навігація та макет",
    app_group_display: "Дисплей і типографіка",
    app_group_motion: "Атмосфера та рух",
    net_proxy_address: "Адреса проксі",
    net_proxy_address_desc:
        "Застосовується до HTTP/HTTPS-запитів і mpv. Підтримує http://, https:// або host:port (типово http://); SOCKS5 не підтримується. Порожньо — вимкнути",
    net_proxy_err_scheme:
        "Схема {scheme}:// не підтримується — використовуйте http:// або https://",
    net_proxy_err_invalid:
        "Некоректна адреса проксі — напр. 127.0.0.1:7890 або http://127.0.0.1:7890",
    net_proxy_https_notice:
        "https:// означає TLS до самого проксі-сервера (локальні проксі зазвичай використовують http://), а mpv обмежено підтримує https://-проксі",
    net_proxy_legacy_split_notice:
        "Досі діють старі роздільні проксі HTTP/HTTPS; натисніть Enter або «Об'єднати й зберегти»",
    net_proxy_unify_save: "Об'єднати й зберегти",
    net_proxy_legacy_single_notice:
        "Only one legacy proxy field is set: API requests use it only for that protocol, but mpv already uses it for all media (including HTTP and private-network targets, with no bypass). Press Enter or click Unify & Save to apply it to both HTTP and HTTPS",
    sys_silent_start_disabled_desc:
        "Спочатку увімкніть автозапуск — тихий запуск діє лише при вході в систему; ручний запуск завжди показує головне вікно",
};
