import { zhCN } from "./zh-CN";

export const ru: typeof zhCN = {
    ...zhCN,
    ov_addr_copy_failed: "Failed to copy local address",
    vp_filter_checking: "Checking…",
    ov_recent_sync: "Последняя синхронизация",
    ov_recent_sync_clear: "Очистить",
    ov_recent_sync_clear_failed: "Failed to clear recent sync history",
    ov_recent_sync_empty: "Нет недавней активности синхронизации",
    ov_recent_sync_completed: "Синхронизация просмотра",
    ov_recent_sync_backfill: "Дозаполнение истории",
    ov_recent_sync_already: "Уже просмотрено",
    ov_recent_sync_failed: "Ошибка синхронизации",
    ov_recent_sync_open_mapping_tip:
        "Открыть сопоставление ID Bangumi для добавления правила",
    ov_recent_sync_search_bangumi: "Найти {target} на Bangumi",
    ov_recent_sync_open_link_tip: "Открыть ссылку",
    ov_recent_sync_multi_bgm: "{count} записей Bangumi",
    ov_recent_sync_movie: "Фильм",
    ov_recent_sync_backfill_eps: "Дозаполнено {range}",
    ov_recent_sync_plus_eps: "Дозаполнено {count} сер.",
    ov_recent_sync_plus_eps_one: "Дозаполнено {count} сер.",
    sys_notifications: "Уведомления",
    sys_sync_notify_mode: "Уведомления о результатах синхронизации",
    sys_sync_notify_mode_desc:
        "Определяет, показывать ли системные уведомления о результатах синхронизации Bangumi / Trakt (не более одного всплывающего окна за сеанс)",
    sys_local_playback_history: "Локальная история воспроизведения",
    sys_local_playback_history_desc:
        "Сохранять завершённое воспроизведение без результатов синхронизации в локальную историю",
    sys_sync_notify_off: "Выкл.",
    sys_sync_notify_failure_only: "Только ошибки",
    sys_sync_notify_all: "Все результаты",

    // App
    app_name: "Kiseki",

    // Common
    add: "Добавить",
    add_placeholder: "Введите и нажмите Enter для добавления",
    open_dir: "Открыть папку",
    loading: "Загрузка конфигурации…",

    // Overview
    page_overview: "Обзор",
    ov_service: "Локальная служба",
    ov_running: "Работает",
    ov_stopped: "Остановлена",
    ov_port: "Порт",
    ov_port_desc: "Локальный адрес прослушивания",
    ov_uptime: "Время работы",
    ov_uptime_desc: "С момента запуска службы",
    ov_address: "Адрес",
    ov_address_desc: "Только localhost",
    ov_config: "Настройки",
    ov_config_file: "Файл конфигурации",
    ov_config_file_desc: "Просмотреть или открыть во внешнем редакторе",
    ov_edit_config: "Изменить конфигурацию",
    ov_restart: "Перезапустить службу",
    ov_restart_desc:
        "Остановить службу, освободить ресурсы и перезапустить с последней конфигурацией",
    ov_about: "О программе",
    ov_about_desc: "Сведения о версии и благодарности open source",
    ov_view: "Просмотр",
    ov_start: "Запустить",
    ov_stop: "Остановить",

    // Toasts
    toast_started: "Служба запущена на порту {port}",
    toast_stopped: "Служба остановлена",
    toast_restarted: "Служба перезапущена на порту {port}",
    toast_start_failed: "Не удалось запустить службу",
    toast_stop_failed: "Не удалось остановить службу",
    toast_restart_failed: "Не удалось перезапустить службу",
    toast_open_failed: "Не удалось открыть",
    sync_not_configured: "Ещё не настроено — сначала заполните поля",

    // Player
    page_player: "Плеер",
    pl_type: "Тип плеера",
    pl_type_desc: "Выберите локальный медиаплеер",
    pl_startup: "Параметры запуска",
    pl_fullscreen: "Полный экран",
    pl_fullscreen_desc: "Запускать плеер в полноэкранном режиме",
    pl_mute: "Запуск без звука",
    pl_mute_desc: "Запускать без звука (mpv --mute=yes)",
    pl_pretty_title: "Красивый заголовок",
    pl_pretty_title_desc: "Добавлять имя сервера в начало заголовка окна плеера",
    pl_kill_start: "Завершать при запуске",
    pl_kill_start_desc: "Завершать существующие процессы плеера при запуске",
    pl_path: "Путь к плееру",
    pl_path_desc:
        "Необязательно — оставьте пустым, чтобы использовать плеер из системного PATH",
    pl_browse: "Обзор…",
    pl_path_error: "Путь не найден — проверьте ввод",
    pl_progress_support:
        "Отчёт о прогрессе: mpv / IINA полностью поддерживаются — обновления в реальном времени во время воспроизведения, запись позиции возобновления при выходе, отметка просмотренного, синхронизация с Trakt / Bangumi и отслеживание по эпизодам. Другие плееры записывают только конечную позицию и синхронизируются при выходе, без отчёта в реальном времени; VLC воспроизводит весь сезон подряд, MPC и dandanplay — по одному эпизоду, а чтение позиции PotPlayer работает только в Windows",
    pl_playback: "Воспроизведение и отметки",
    pl_completion_percent: "Порог завершения (%)",
    pl_completion_percent_desc:
        "Отмечать как просмотренное и синхронизировать с Bangumi / Trakt, когда прогресс просмотра достигнет этого процента или превысит его; ниже позиция сохраняется для продолжения (по умолчанию 90%, диапазон 1–100).",
    pl_completion_percent_invalid: "Порог завершения должен быть от 1 до 100",
    pl_resume_rewind_sec: "Откат при продолжении (с)",
    pl_resume_rewind_sec_desc:
        "Секунды отката при сохранении незавершённой позиции продолжения; 0 сохраняет точную позицию остановки (по умолчанию 2, диапазон 0–60).",
    pl_resume_rewind_sec_invalid: "Откат при продолжении должен быть от 0 до 60 секунд",
    pl_chapters_priority: "Вставка глав из облака (mpv)",
    pl_chapters_priority_desc:
        "Управляет вставкой в mpv меток вступления, титров и глав Emby/Jellyfin: сохранять встроенные главы и вставлять только при их отсутствии (по умолчанию), всегда перезаписывать облачными главами или отключить.",
    pl_chapters_priority_fallback: "Сначала встроенные (запасной вариант)",
    pl_chapters_priority_override: "Сначала облако (перезаписать)",
    pl_chapters_priority_off: "Выкл.",

    // Version prefer
    page_vp: "Предпочтения версии",
    vp_priority: "Порядок приоритета версий",
    vp_keywords: "Метки версий",
    vp_keywords_desc:
        "При наличии нескольких файлов для одного эпизода побеждает тот, чей путь соответствует метке выше всего в списке. Пример: «TeamX → GroupA → StreamB» — если существуют все три версии, выбирается TeamX; иначе GroupA; и так далее",
    vp_keywords_placeholder: "напр. TeamX, GroupA, StreamB",
    vp_playlist: "Применять к плейлисту",
    vp_playlist_desc: "Использовать приоритет версии при создании плейлиста",
    vp_subtitle: "Предпочтения субтитров",
    vp_sub_priority: "Приоритет субтитров",
    vp_sub_priority_desc: "Сопоставлять ключевые слова дорожек субтитров по порядку",
    vp_sub_priority_placeholder: "напр. Упрощённый, CHS",
    vp_sub_extract: "Извлечение субтитров между версиями",
    vp_sub_extract_desc: "Извлекать субтитры из других версий, если в текущей их нет",
    vp_sub_extract_placeholder: "напр. CHS, Упрощённый",
    vp_limits: "Ограничения плейлиста",
    vp_max_eps: "Макс. эпизодов за сеанс",
    vp_max_eps_desc:
        "Эпизоды обрезаются при достижении этого предела; 0 или пусто означает без ограничений (рекомендуется: 10–100)",
    vp_filter: "Отпечаток версии",
    vp_filter_desc:
        "Извлекает характеристики версии из пути текущего воспроизводимого файла в качестве «отпечатка». В плейлист включаются только эпизоды, пути которых содержат точно такой же набор характеристик, фиксируя весь сезон на одной версии. Пример: если регекс соответствует «TeamX» и «1080p» в текущем файле, включаются только эпизоды, содержащие оба слова (пусто = без фильтра)",
    vp_filter_placeholder: "напр. |TeamX|1080p|CHS",
    vp_filter_valid: "Допустимое регулярное выражение",
    vp_filter_invalid: "Недопустимое регулярное выражение",

    // Network
    page_network: "Сеть",
    net_proxy_http: "HTTP прокси",
    net_proxy_https: "HTTPS прокси",
    net_proxy_socks5: "SOCKS5 прокси",
    net_proxy_desc:
        "Только host:port; вставьте полный URL для автоопределения схемы; оставьте пустым для отключения",
    net_proxy_https_desc:
        "Используется для зашифрованных (HTTPS) соединений; если пусто, возвращается к HTTP-прокси; тот же формат, что и HTTP",
    net_proxy_socks5_desc:
        "Проксирует весь трафик протоколов; идеально для сетей без HTTP-туннеля; оставьте пустым для отключения",
    net_proxy_enabled: "Включить прокси",
    net_proxy_enabled_desc:
        "При отключении URL сохраняется, но все соединения прямые; приватные IP (192.168.x, 10.x и др.) всегда обходят прокси автоматически",
    net_skip_tls: "Пропускать проверку TLS",
    net_skip_tls_desc: "Для самоподписанных медиасерверов — небезопасно",
    net_redirect: "Обнаружение перенаправлений",
    net_redirect_hosts: "Хосты для проверки перенаправлений",
    net_redirect_hosts_desc:
        "URL потоков этих хостов проверяются на перенаправления 30x перед передачей плееру (по умолчанию пусто)",

    // System
    page_system: "Система",
    sys_appearance: "Оформление",
    sys_theme: "Тема",
    sys_theme_desc: "Светлая, тёмная или как в системе",
    sys_lang: "Язык",
    sys_lang_desc: "Язык интерфейса",
    sys_theme_system: "Системная",
    sys_theme_light: "Светлая",
    sys_theme_dark: "Тёмная",
    sys_lang_system: "Системный",
    sys_display: "Дисплей",
    sys_font_size: "Размер шрифта",
    sys_font_size_desc: "Настроить размер текста интерфейса",
    sys_zoom: "Масштаб интерфейса",
    sys_zoom_desc: "Общий зум HiDPI / высокого разрешения — текущий DPR: {dpr}",
    sys_font: "Шрифт интерфейса",
    sys_font_desc: "Выберите шрифт интерфейса",
    sys_font_default: "По умолчанию (system-ui)",
    sys_startup: "Запуск",
    sys_autostart: "Запускать при входе",
    sys_autostart_desc: "Автоматически запускать приложение после входа в систему",
    sys_silent_start: "Тихий запуск",
    sys_silent_start_desc:
        "Скрывать в трей только при автозапуске; при ручном запуске главное окно всегда открывается",
    sys_service: "Local Service",
    sys_listen_port: "Listen Port",
    sys_listen_port_desc:
        "Port used by the browser userscript to reach the local service. Changing it restarts the service automatically and must match the userscript port.",
    sys_listen_port_invalid: "Port must be between 1 and 65535; corrected automatically",
    sys_logs_title: "Журналы",
    sys_log_level: "Уровень журнала",
    sys_log_level_desc:
        "Установите Debug для более подробного вывода при устранении неполадок",
    sys_log_max_size: "Макс. размер журнала (МБ)",
    sys_log_max_size_desc:
        "Переходить на новый файл, когда текущий превышает этот размер (20–200 МБ)",
    sys_log_max_size_capped: "Ограничено максимумом в 200 МБ",
    sys_log_max_size_floored: "Поднято до минимума в 20 МБ",
    sys_log_max_files: "Макс. файлов журнала",
    sys_log_max_files_desc:
        "Количество хранимых файлов журнала с ротацией (1–14); самый старый удаляется",
    sys_log_max_files_capped: "Ограничено максимумом в 14 файлов",
    sys_log_mask: "Маскировать конфиденциальные токены",
    sys_log_mask_desc: "Заменять конфиденциальный текст в журналах заполнителями",
    sys_cache: "Кэш",
    sys_cache_size: "Текущий размер кэша",
    sys_cache_size_desc:
        "Дисковое пространство, используемое журналами и другим кэшем во время выполнения",
    sys_cache_clear: "Очистить кэш",
    sys_cache_clear_desc: "Очистить файлы журнала, чтобы освободить место на диске",
    cache_confirm_title: "Очистить кэш",
    cache_confirm_message:
        "Перед очисткой кэша службу необходимо остановить, иначе записываемые журналы могут оказаться несогласованными. Подтвердите, что служба остановлена, и продолжить?",
    cache_confirm_ok: "Очистить",
    cache_confirm_cancel: "Отмена",
    cache_stop_first: "Остановите службу перед очисткой кэша",
    cache_cleared: "Кэш очищен, освобождено {size}",
    sys_general: "Общие",
    sys_about: "О программе",
    sys_about_desc: "Сведения о версии и благодарности open source",
    sys_download: "Загрузки",
    sys_speed_limit: "Ограничение скорости (МиБ/с)",
    sys_speed_limit_desc:
        "Ограничивает пропускную способность, используемую загрузками и предзагрузочным кэшем (МиБ/с); 0 = без ограничений",
    sys_download_note:
        "Предзагрузка и режим загрузки запускаются командами пользовательского скрипта браузера, а не переключаются здесь: «кэшировать во время воспроизведения» в скрипте — это предзагрузка, а «только загрузка» — режим загрузки; режим загрузки также требует, чтобы учётная запись вашего медиасервера разрешала загрузку ресурсов",
    sys_trakt: "Скробблинг Trakt.tv",
    sys_trakt_sync_note:
        "Когда воспроизведение заканчивается, ваш просмотр автоматически синхронизируется с Trakt: достижение примерно 80 % или более отмечает эпизод как просмотренный, ниже — остаётся без отметки; другие эпизоды того же сезона, уже завершённые на вашем медиасервере, также отмечаются, без дублирования уже имеющихся. Ниже 80 % ваша позиция запоминается, чтобы продолжить позже, а следующий эпизод появляется в «Продолжить просмотр»; повторный просмотр того же эпизода записывает его снова — допустим ли короткий интервал, управляется переключателем «разрешить дубликаты» ниже.",
    sys_trakt_enabled: "Включить синхронизацию Trakt",
    sys_trakt_enabled_desc:
        "Если выключено, данные просмотров не синхронизируются с Trakt",
    sys_trakt_setup_copy_failed: "Не удалось скопировать — выделите и скопируйте вручную",
    sys_trakt_id: "Client ID",
    sys_trakt_id_desc:
        "Необязательно: оставьте пустым, чтобы использовать встроенный вход Kiseki; заполняйте только для собственного приложения Trakt",
    sys_trakt_id_placeholder: "Необязательно: Client ID вашего приложения Trakt",
    sys_trakt_secret: "Client Secret",
    sys_trakt_secret_desc:
        "Необязательно: только для собственного конфиденциального приложения Trakt; оставьте пустым для входа по коду устройства без ключа",
    sys_trakt_secret_placeholder: "Необязательно: Client Secret вашего приложения",
    sys_trakt_host: "Включить хост",
    sys_trakt_host_desc:
        "Ключевые слова хостов через запятую, оставьте пустым для отключения；напр. emby.local, 192.168.1",
    sys_trakt_host_placeholder: "напр. localhost, 192.168., emby.example.com",
    sys_trakt_dup: "Разрешить повторную отметку",
    sys_trakt_dup_desc:
        "Если включено, каждое завершение повторно отмечает тот же эпизод/фильм; если выключено, применяется дедупликация с задержкой: тот же элемент, завершённый снова в пределах заданного ниже окна задержки, отмечается только один раз (дозаписанные более ранние эпизоды всегда дедуплицируются)",
    sys_trakt_dup_throttle: "Задержка повторной отметки (секунды)",
    sys_trakt_dup_throttle_desc:
        "Действует, когда «Разрешить повторную отметку» выключено: тот же элемент, завершённый снова в течение этого числа секунд, записывается только один раз. Минимум 120 с",
    sys_trakt_dup_throttle_invalid:
        "Ограничение должно быть от 0 до 2 592 000 секунд (30 дней); исправлено автоматически",
    sys_bangumi: "Отслеживание Bangumi.tv",
    sys_bangumi_sync_note:
        "Когда воспроизведение заканчивается, ваш просмотр автоматически синхронизируется с Bangumi: достижение ≥ 80 % отмечает текущий эпизод как просмотренный, ниже — остаётся без отметки; другие эпизоды того же сезона, уже завершённые на медиасервере, также добавляются без дублирования. Если нечего отмечать (< 80 % и нет истории), произведение переводится в статус «смотрю» только при условии, что эффективное время просмотра ≥ 20 секунд, иначе запись пропускается для предотвращения случайных добавлений.",
    sys_bangumi_enabled: "Включить синхронизацию Bangumi",
    sys_bangumi_enabled_desc:
        "Если выключено, данные просмотров не синхронизируются с Bangumi",
    sys_bangumi_host: "Включить хост",
    sys_bangumi_host_desc:
        "Ключевые слова хостов через запятую, оставьте пустым для отключения；напр. emby.local, 192.168.1",
    sys_bangumi_host_placeholder: "напр. localhost, 192.168., emby.example.com",
    sys_bangumi_user: "Имя пользователя / UID",
    sys_bangumi_user_desc: "Имя пользователя bgm.tv или цифры в bgm.tv/user/123456",
    sys_bangumi_user_placeholder: "напр. 123456",
    sys_bangumi_token: "Токен доступа",
    sys_bangumi_token_desc:
        "Создаётся на next.bgm.tv/demo/access-token — оставьте пустым для отключения",
    sys_bangumi_token_placeholder: "Оставьте пустым, чтобы отключить Bangumi",
    sys_bangumi_private: "Личная коллекция",
    sys_bangumi_private_desc:
        "Скрывать только что синхронизированные записи из вашего публичного профиля",
    sys_bangumi_genres: "Фильтр жанров",
    sys_bangumi_genres_desc:
        "Регулярное выражение, сопоставляемое с жанрами сериала; синхронизируются только подходящие сериалы",
    sys_bangumi_genres_placeholder: "动画|anime",
    sys_bangumi_map: "Сопоставление ID",
    sys_bangumi_map_desc:
        "Привязать сериал или фильм tmdb/imdb/tvdb к точному объекту Bangumi; имеет высший приоритет. Три формата сезона: целый сезон (S4), закрытый диапазон эпизодов (S5E1~S5E50, только эпизоды 1–50), открытый диапазон (S5E51++, с эпизода 51 и далее). E±N справа сдвигает локальный индекс эпизода на порядковый номер Bangumi. Примеры: tmdb:10000|type:tv|S4 -> bgm:20000|E+59; tmdb:10000|type:tv|S5E1~S5E50 -> bgm:20001; tmdb:10000|type:tv|S5E51++ -> bgm:20002; tmdb:10001|type:movie -> bgm:30000. Без type выводится из сезона (наличие сезона означает TV, иначе фильм)",
    map_placeholder: "tmdb:10000|type:tv|S4 -> bgm:20000|E+59",
    map_check: "Проверить и добавить",
    map_remove: "Удалить",
    map_copy: "Копировать",
    map_group_add: "Новая группа",
    map_group_name_placeholder: "Название группы",
    map_group_add_confirm: "Создать",
    map_group_delete: "Удалить группу",
    map_group_delete_confirm: "Удалить группу «{name}» и все её записи?",
    map_item_delete_title: "Удалить запись",
    map_item_delete_confirm: "Удалить эту запись?\n{entry}",
    map_group_default_label: "По умолчанию",
    map_export: "Экспортировать",
    map_export_done: "Сопоставления экспортированы",
    map_import: "Импортировать",
    map_import_prefer: "Приоритет импорта (перезаписать локальные конфликты)",
    map_import_done: "Импорт завершён: добавлено {added}, заменено {replaced}",
    map_import_url: "Импортировать с URL",
    map_import_url_placeholder: "https://example.com/bangumi_map.json",
    map_import_url_confirm: "Импортировать",
    cfg_backup_busy: "Резервное копирование…",
    cfg_write_in_progress:
        "Другое изменение настроек ещё сохраняется — попробуйте через мгновение",
    cfg_importing: "Импортирование…",
    bgm_auto_mark_subject_watched: "Автоотметка как просмотрено",
    bgm_auto_mark_subject_watched_desc:
        "Автоматически отмечать всю запись как просмотренную, когда все её основные эпизоды отмечены как просмотренные",
    bgm_history_follow_media_server: "История следует за медиасервером",
    bgm_history_follow_media_server_desc:
        "Когда сезон медиасервера соответствует нескольким коллекциям Bangumi, также заполняются более ранние коллекции, отмеченные сервером как просмотренные. Если выключено, заполняется только коллекция текущего эпизода.",
    bgm_date_preference: "Дата выхода для сопоставления эпизодов",
    bgm_date_preference_desc:
        "Источник даты выхода для точного сопоставления эпизодов, когда сезоны медиасервера отличаются от коллекций Bangumi (разделённые арки, фильмы или длинные непрерывные сериалы). Выбор TMDB исправляет неверные номера эпизодов из-за ошибок локальных метаданных.",
    bgm_date_preference_emby: "Медиасервер (по умолчанию)",
    bgm_date_preference_tmdb: "TMDB",
    bgm_mark_watching: "Отметить как «смотрю»",
    bgm_mark_watching_desc:
        "Вкл.: частичный просмотр помечает произведение как «смотрю». Выкл.: статус обновляется только после полного просмотра эпизода.",
    map_err_empty: "Введите сопоставление",
    map_err_format: "Неверный формат — ожидается «LHS -> RHS»",
    map_err_provider: "Неизвестный источник; поддерживаются только tmdb / imdb / tvdb",
    map_err_provider_id: "Неверный ID (tmdb/tvdb числовой, imdb начинается с tt)",
    map_err_type: "type должен быть tv или movie",
    map_err_season: "Неверный сезон; ожидается положительное целое число, например S4",
    map_err_ep_range:
        "Неверный диапазон эпизодов; используйте S5E106~S5E157 (закрытый) или S5E158++ (открытый); начало не может быть больше конца",
    map_err_subject: "Неверный ID объекта Bangumi; ожидается положительное целое число",
    map_err_offset:
        "Неверное смещение эпизодов; ожидается целое число, например E+59 или E-3",
    map_err_movie_season: "Фильм не может иметь смещение сезона или эпизода",
    map_err_duplicate: "Идентичное сопоставление уже существует",
    sync_refresh: "Обновить авторизацию",
    sync_refreshing: "Обновление…",
    sync_authorize_opened: "Страница авторизации открыта — завершите её в браузере",
    sync_auth_valid: "Авторизация действительна",
    sync_start_service_first: "Сначала запустите службу",
    sync_refresh_confirm_title: "Обновить авторизацию",
    sync_refresh_confirm_message:
        "Обновить авторизацию вручную сейчас? Если текущий токен недействителен, страница авторизации откроется в браузере.",
    sync_refresh_confirm_ok: "Обновить",
    sync_test: "Проверить авторизацию",
    sync_test_desc: "Проверить, работают ли текущие учётные данные",
    sync_testing: "Проверка…",
    sync_test_ok: "Авторизация работает",
    sync_test_fail:
        "Сбой авторизации — конфигурация может быть неверной или ещё не авторизована. Нажмите «Обновить авторизацию» в правом верхнем углу.",
    sync_incomplete: "Конфигурация неполна — заполните обязательные поля перед проверкой",

    // Config tab (config file + backup / restore / reset / update)
    page_config: "Конфигурация",
    cfg_file_title: "Файл конфигурации",
    cfg_backup_title: "Резервное копирование и восстановление",
    cfg_backup_now: "Создать резервную копию",
    cfg_backup_now_desc:
        "Упаковать текущую конфигурацию в zip-резервную копию с меткой времени",
    cfg_backup_done: "Конфигурация сохранена",
    cfg_backup_list: "Резервные копии",
    cfg_backup_list_desc: "Хранится до 5 резервных копий — сейчас {count}",
    cfg_backup_empty: "Резервных копий пока нет",
    cfg_view: "Просмотр",
    cfg_restore: "Восстановить",
    cfg_delete: "Удалить",
    cfg_import: "Импортировать резервную копию",
    cfg_import_desc: "Импортировать и восстановить конфигурацию из внешнего zip-файла",
    cfg_restore_done: "Конфигурация восстановлена",
    cfg_restore_confirm_title: "Восстановить конфигурацию",
    cfg_restore_confirm_message:
        "Перезаписать текущую конфигурацию резервной копией «{name}»? Это нельзя отменить.",
    cfg_restore_progress_title: "Восстановление конфигурации",
    cfg_restore_progress_message:
        "Конфигурация записывается и применяется к локальной службе. Не закрывайте приложение до завершения.",
    cfg_restore_progress_label: "Применение конфигурации {progress}%",
    cfg_restore_progress_waiting: "Завершение применения конфигурации…",
    cfg_restore_failed_title: "Ошибка восстановления",
    cfg_restore_error_ack: "ОК",
    cfg_restore_error_read:
        "Не удалось прочитать файл резервной копии. Проверьте, что он существует и доступен.",
    cfg_restore_error_zip:
        "Не удалось разобрать файл резервной копии. Выберите действительный zip с резервной копией конфигурации.",
    cfg_restore_error_missing_config:
        "В резервной копии отсутствует содержимое конфигурации. Выберите правильный файл резервной копии.",
    cfg_restore_error_invalid_config:
        "Формат конфигурации в резервной копии недействителен. Текущая конфигурация не была перезаписана.",
    cfg_restore_error_write:
        "Не удалось записать конфигурацию. Проверьте место на диске и права доступа к файлам, затем повторите попытку.",
    cfg_restore_error_apply:
        "Конфигурация записана, но не удалось применить её к локальной службе. Перезапустите приложение и проверьте конфигурацию.",
    cfg_restore_error_internal:
        "Задача восстановления неожиданно остановилась. Перезапустите приложение и повторите попытку.",
    cfg_restore_error_generic:
        "Не удалось восстановить конфигурацию. Повторите попытку позже.",
    cfg_import_confirm_title: "Импортировать и восстановить конфигурацию",
    cfg_import_confirm_message:
        "Импортировать эту резервную копию и перезаписать текущую конфигурацию? Это нельзя отменить.",
    cfg_delete_confirm_title: "Удалить резервную копию",
    cfg_delete_confirm_message: "Удалить резервную копию «{name}»?",
    cfg_reset_title: "Сброс",
    cfg_reset: "Сбросить к значениям по умолчанию",
    cfg_reset_desc: "Восстановить все настройки до значений по умолчанию",
    cfg_reset_done: "Конфигурация сброшена к значениям по умолчанию",
    cfg_reset_confirm_title: "Сбросить конфигурацию",
    cfg_reset_confirm_message:
        "Сбросить к конфигурации по умолчанию? Текущая конфигурация будет перезаписана — это нельзя отменить.",
    cfg_update_title: "Обновление",
    cfg_update_auto: "Автопроверка обновлений",
    cfg_update_auto_desc:
        "Проверять новые выпуски на GitHub при запуске и показывать подсказку в обзоре",
    cfg_update_channel: "Канал обновлений",
    cfg_update_channel_desc:
        "Stable отслеживает релизы upstream; Nightly отслеживает сборки разработки, по-прежнему показывая более новые стабильные релизы upstream",
    cfg_update_channel_stable: "Stable",
    cfg_update_channel_nightly: "Nightly",
    cfg_update_check: "Проверить сейчас",
    cfg_update_check_desc: "Проверить на GitHub более новую версию прямо сейчас",
    cfg_update_checking: "Проверка…",
    cfg_update_check_failed:
        "Не удалось проверить обновления. Попробуйте повторить позже.",
    cfg_update_available: "Найдена новая версия v{version}",
    cfg_update_latest: "У вас последняя версия v{version}",
    cfg_update_current_ver: "Текущая версия",
    cfg_update_latest_ver: "Последняя версия",
    cfg_update_up_to_date: "Актуальная версия",
    cfg_update_install: "Скачать и установить",

    // Update banner (overview)
    ov_update_available: "Доступна новая версия v{version}",
    ov_update_action: "Установить обновление",
    ov_update_dismiss: "Пропустить эту версию",
    ov_update_downloading: "Загрузка обновления…",
    ov_update_failed: "Ошибка обновления",
    ov_update_rate_limited:
        "Достигнут лимит запросов GitHub. Повторите позже или смените сетевой узел.",
    ov_update_checksum_mismatch:
        "Ошибка проверки целостности пакета (несовпадение SHA-256). Установка отменена; повторите попытку.",
    ov_update_extracting: "Распаковка обновления…",
    ov_update_installing: "Установка новой версии…",
    ov_update_completed: "Обновлено до {version}",
    ov_update_in_progress: "Обновление уже выполняется",
    sys_privacy: "Конфиденциальность",
    sys_no_progress: "Отключить отчёт о прогрессе в реальном времени",
    sys_no_progress_desc:
        "Во время воспроизведения пульс-обновления прогресса не отправляются в Emby/Jellyfin; при выходе конечная позиция передаётся, если не достигнут порог завершения, иначе элемент отмечается как просмотренный",
    sys_brand_logo: "Показывать область бренда",
    sys_brand_logo_desc:
        "Скрывает название бренда рядом со значком Kiseki в верхней панели; сам значок остаётся кнопкой локального сервиса",
    sys_brand_name: "Название бренда",
    sys_brand_name_desc:
        "Оставьте пустым, чтобы автоматически использовать встроенное локализованное название",
    sys_app_icon: "Пользовательский значок",
    sys_app_icon_desc:
        "Выберите PNG-изображение для значка бренда в окне; минимальное разрешение 512x512",
    sys_app_icon_choose: "Выбрать изображение",
    sys_app_icon_reset: "Сбросить",
    sys_app_icon_saved: "Значок обновлён",
    sys_app_icon_reset_done: "Значок по умолчанию восстановлен",
    sys_app_icon_too_small:
        "Разрешение изображения слишком низкое ({size}); требуется минимум 512x512",
    sys_app_icon_invalid: "Выберите корректное PNG-изображение",
    sys_ui_style: "Визуальный стиль",
    sys_ui_style_desc:
        "Фирменный стиль Kiseki (все 12 старых палитр по-прежнему доступны)",
    sys_ui_style_classic: "Obsidian",
    sys_ui_style_charcoal: "Charcoal",
    sys_ui_style_slate: "Slate",
    sys_live_backdrop: "Размытие фона в реальном времени",
    sys_live_backdrop_desc:
        "Когда выключено, используется статичный материал для стабильной прокрутки; когда включено, содержимое за окном действительно размывается, но требуется более высокая производительность",
    sys_material_blur: "Размытие фона",
    sys_material_blur_desc:
        "Настройте радиус размытия материала; большие значения сильнее размывают содержимое под окном",
    sys_center_nav: "Центрировать боковую панель",
    sys_center_nav_desc: "Центрировать вкладки боковой панели по вертикали как группу",

    // Log levels
    log_error: "Error — только сбои",
    log_warn: "Warn — аномальные состояния",
    log_info: "Info — по умолчанию, повседневная работа",
    log_debug: "Debug — устранение неполадок",
    log_trace: "Trace — полная детализация",

    // Logs page
    page_logs: "Журналы",
    logs_app: "Журнал приложения",
    logs_mpv: "Журнал mpv",
    logs_filter: "Фильтр…",
    logs_clear: "Очистить",
    logs_clear_confirm: "Точно очистить?",
    logs_clearing: "Очистка…",
    logs_clear_failed: "Не удалось очистить журнал",
    logs_clear_failed_detail:
        "Не удалось очистить журнал: {kind}, этап: {stage}, путь: {path}",
    logs_bottom: "↓ Вниз",
    logs_empty: "Ожидание вывода журнала…",
    logs_no_mpv:
        "Журнал mpv не найден — нажмите «Выбрать журнал mpv», чтобы загрузить его",
    logs_lines: "строк",
    logs_lines_one: "строка",
    logs_loading_older: "Загрузка более старых журналов…",
    logs_scroll_older: "Прокрутите вверх, чтобы загрузить более старые журналы",
    logs_open_folder: "Открыть папку журналов",
    logs_pick_mpv: "Выбрать журнал mpv",
    logs_reset_mpv: "Сбросить к стандартному",
    logs_reset_mpv_title: "Вернуться к стандартному журналу mpv в папке журналов",
    logs_anon: "Анонимно",
    logs_anon_title:
        "Скрывать ID устройства, токены, IP, ID пользователя, хост URL и имена пользователей Bangumi / Trakt только в просмотре, удобно для обмена скриншотами; файл журнала не изменяется — редактирование файла по-прежнему следует переключателю «Конфиденциальный текст»",

    // About modal
    about_thanks: "Благодарности",
    about_thanks_desc: "за бесконечное вдохновение",
    about_version_label: "Версия",

    // Autostart toasts
    autostart_on: "Запуск при входе включён",
    autostart_off: "Запуск при входе отключён",

    // Font size options
    font_12: "12px (компактный)",
    font_13: "13px (по умолчанию)",
    font_14: "14px (удобный)",
    font_15: "15px (крупный)",
    font_16: "16px (очень крупный)",

    // Download
    page_download: "Загрузки",
    dl_folder: "Папка загрузок",
    dl_folder_desc: "Оставьте пустым для папки по умолчанию системы",
    dl_browse: "Обзор…",
    dl_placeholder: "",
    dl_path_error: "Путь не существует, проверьте ввод",

    // Bangumi duplicate throttle
    sys_bangumi_dup: "Разрешить дублирующиеся отметки",
    sys_bangumi_dup_desc:
        "Когда включено, повторно отмечает одинаковый эпизод/фильм каждый раз, когда вы заканчиваете его смотреть; когда выключено, активируется дедупликация с ограничением: одна и та же запись отмечается только один раз в течение окна ограничения, заданного ниже",
    sys_bangumi_dup_throttle: "Время ограничения дублирующихся отметок (секунды)",
    sys_bangumi_dup_throttle_desc:
        "Активно когда Разрешить дублирующиеся отметки выключено: одна и та же запись фиксируется не более одного раза в течение этого количества секунд; минимум 120 секунд",
    sys_bangumi_dup_throttle_invalid:
        "Ограничение должно быть от 0 до 2 592 000 секунд (30 дней); исправлено автоматически",

    // TMDB
    sys_tmdb: "Интеграция TMDB",
    sys_tmdb_key: "Ключ API",
    sys_tmdb_key_desc:
        "Ключ API TMDB для получения метаданных, отсутствующих на медиасервере, при синхронизации.",
    sys_tmdb_api_link: "Создать ключ API",
    sys_tmdb_key_placeholder: "",

    // ── Brand refresh (v7) — English fallback ────────────────────────────────
    nav_top_overview: "Главная",
    nav_top_play: "Play",
    nav_top_sync: "Sync",
    nav_top_logs: "Logs",
    nav_top_prefs: "Prefs",
    sub_player: "Player",
    sub_version_prefer: "Версия и субтитры",
    sub_bangumi: "Bangumi",
    sub_trakt: "Trakt",
    sub_logs_app: "Kiseki Log",
    sub_logs_mpv: "mpv Log",
    sub_prefs_system: "Система",
    sub_prefs_network: "Сеть и загрузки",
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
    ov_home_facade_records_sub: "После занавеса этот миг остаётся.",
    ov_home_timeline_lift: "Открыть Timeline",
    ov_home_curtain_pull: "Показать циферблат",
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
    tag_add_duplicate: "Дублирующиеся записи пропускаются",
    tag_add_invalid: "Введите корректную запись",
    tag_add_failed: "Не удалось сохранить — ввод сохранён; попробуйте ещё раз",
    sync_host_scope_wildcard:
        "«.» означает все серверы и не может быть добавлена здесь — выберите «Все серверы» выше или удалите её",
    trakt_queued: "В очереди: {action} — выполнится после завершения текущего изменения",
    trakt_queued_cancel: "Отменить очередь",
    trakt_queued_dropped: "Действие в очереди отменено: {action}",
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
    sys_nav_layout: "Расположение навигации",
    sys_nav_layout_desc: "Верхняя панель по умолчанию или сворачиваемая боковая панель",
    sys_nav_layout_topbar: "Верхняя панель",
    sys_nav_layout_console: "Боковая панель",
    sys_platform_columns: "Колонки платформ",
    sys_platform_columns_desc:
        "По умолчанию компактный поток в строке или фиксированные колонки с выравниванием по Bangumi / Trakt",
    sys_platform_columns_compact: "Компактный",
    sys_platform_columns_equal: "Равные колонки",
    sys_air_depth: "Глубина воздуха",
    sys_air_depth_desc: "Нейтральный верхний блик и едва заметная нижняя атмосфера",
    side_collapse: "Свернуть боковую панель",
    side_expand: "Развернуть боковую панель",
    ov_day_meta: "{date} · {count} элементов",
    ov_day_meta_one: "{date} · {count} элемент",
    ov_day_count: "{count} элементов",
    ov_day_count_one: "{count} элемент",
    ov_day_fail_count: "{count} с ошибкой",
    ov_day_fail_jump_tip: "Перейти к сегодняшним неудачным записям",
    ov_today_digest: "Сегодня",
    ov_today_tick_failed: "Синхронизация не удалась",
    ov_recent_sync_extra_items: "Дозаполнено {count} элементов",
    ov_recent_sync_extra_items_one: "Дозаполнено {count} элемент",

    // Settings IA & unified proxy
    sub_prefs_appearance: "Внешний вид",
    sub_sync_records: "История и уведомления",
    sub_logs_settings: "Настройки журнала",
    pl_playlist: "Плейлист",
    app_group_theme: "Тема и цвета",
    app_group_layout: "Навигация и макет",
    app_group_display: "Экран и шрифты",
    app_group_motion: "Атмосфера и анимация",
    net_proxy_address: "Адрес прокси",
    net_proxy_address_desc:
        "Применяется к HTTP/HTTPS-запросам и mpv. Поддерживаются http://, https:// или host:port (по умолчанию http://); SOCKS5 не поддерживается. Пусто — отключить",
    net_proxy_err_scheme:
        "Протокол {scheme}:// не поддерживается — используйте http:// или https://",
    net_proxy_err_invalid:
        "Некорректный адрес прокси — например, 127.0.0.1:7890 или http://127.0.0.1:7890",
    net_proxy_https_notice:
        "https:// означает TLS-подключение к самому прокси-серверу (локальные прокси обычно используют http://), а поддержка https://-прокси в mpv ограничена",
    net_proxy_legacy_split_notice:
        "Всё ещё действуют прежние раздельные настройки HTTP/HTTPS-прокси; нажмите Enter или «Объединить и сохранить»",
    net_proxy_unify_save: "Объединить и сохранить",
    net_proxy_legacy_single_notice:
        "Only one legacy proxy field is set: API requests use it only for that protocol, but mpv already uses it for all media (including HTTP and private-network targets, with no bypass). Press Enter or click Unify & Save to apply it to both HTTP and HTTPS",
    sys_silent_start_disabled_desc:
        "Сначала включите автозапуск — тихий запуск действует только при входе в систему; ручной запуск всегда открывает окно",
};
