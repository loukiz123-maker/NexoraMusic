use crate::audio::EqSupport;
use crate::eq::{
    self, band_label, format_db, EqSettings, BAND_FREQUENCIES_HZ, MAX_GAIN_DB, MAX_LIMITER_DB,
    MAX_PREAMP_DB, MAX_Q, MIN_GAIN_DB, MIN_LIMITER_DB, MIN_PREAMP_DB, MIN_Q,
};
use crate::domain::Settings;
use gtk::prelude::*;

/// Компактная панель эквалайзера. Все элементы создаются один раз,
/// значения синхронизируются из настроек через `app.rs`.
pub(crate) struct EqWidgets {
    pub(crate) toggle: gtk::Switch,
    pub(crate) state_label: gtk::Label,
    pub(crate) engine_label: gtk::Label,
    pub(crate) preset: gtk::DropDown,
    pub(crate) flat: gtk::Button,
    pub(crate) slot_a: gtk::ToggleButton,
    pub(crate) slot_b: gtk::ToggleButton,
    pub(crate) band_scales: Vec<gtk::Scale>,
    pub(crate) band_values: Vec<gtk::Label>,
    pub(crate) preamp: gtk::Scale,
    pub(crate) preamp_value: gtk::Label,
    pub(crate) headroom: gtk::Label,
    pub(crate) q_scale: gtk::Scale,
    pub(crate) q_value: gtk::Label,
    pub(crate) limiter: gtk::Switch,
    pub(crate) limiter_threshold: gtk::Scale,
    pub(crate) limiter_value: gtk::Label,
    pub(crate) meter: gtk::LevelBar,
    pub(crate) peak: gtk::Label,
    pub(crate) clip: gtk::Label,
}

pub(crate) struct ScanWidgets {
    pub(crate) row: gtk::Box,
    pub(crate) label: gtk::Label,
    pub(crate) cancel: gtk::Button,
    pub(crate) folders_actions: gtk::Box,
    pub(crate) disks: gtk::Button,
    pub(crate) mp3_only: gtk::CheckButton,
}

pub(crate) struct UiWidgets {
    pub(crate) window: gtk::ApplicationWindow,
    pub(crate) stack: gtk::Stack,
    pub(crate) queue_nav: gtk::Button,
    pub(crate) tracks_nav: gtk::Button,
    pub(crate) artists_nav: gtk::Button,
    pub(crate) albums_nav: gtk::Button,
    pub(crate) folders_nav: gtk::Button,
    pub(crate) playlists_nav: gtk::Button,
    pub(crate) now_playing_nav: gtk::Button,
    pub(crate) missing_nav: gtk::Button,
    pub(crate) eq_nav: gtk::Button,
    pub(crate) folder_button: gtk::Button,
    pub(crate) rescan_button: gtk::Button,
    pub(crate) open_button: gtk::Button,
    pub(crate) reset_button: gtk::Button,
    pub(crate) heading: gtk::Label,
    pub(crate) search: gtk::SearchEntry,
    pub(crate) sort_dropdown: gtk::DropDown,
    pub(crate) actions: gtk::Box,
    pub(crate) create_playlist_button: gtk::Button,
    pub(crate) rename_playlist_button: gtk::Button,
    pub(crate) delete_playlist_button: gtk::Button,
    pub(crate) add_list_button: gtk::Button,
    pub(crate) move_up_button: gtk::Button,
    pub(crate) move_down_button: gtk::Button,
    pub(crate) remove_track_button: gtk::Button,
    pub(crate) list: gtk::ListBox,
    pub(crate) scroll: gtk::ScrolledWindow,
    pub(crate) status: gtk::Label,
    pub(crate) cover_image: gtk::Picture,
    pub(crate) cover_fallback: gtk::Label,
    pub(crate) now_picture: gtk::Picture,
    pub(crate) title: gtk::Label,
    pub(crate) artist: gtk::Label,
    pub(crate) prev: gtk::Button,
    pub(crate) play: gtk::Button,
    pub(crate) stop: gtk::Button,
    pub(crate) next: gtk::Button,
    pub(crate) repeat: gtk::Button,
    pub(crate) shuffle: gtk::ToggleButton,
    pub(crate) time: gtk::Label,
    pub(crate) seek: gtk::Scale,
    pub(crate) volume: gtk::Scale,
    pub(crate) mute: gtk::ToggleButton,
    pub(crate) eq: EqWidgets,
    pub(crate) scan: ScanWidgets,
    pub(crate) track_menu: gtk::PopoverMenu,
    pub(crate) group_menu: gtk::PopoverMenu,
}

pub(crate) fn build(
    app: &gtk::Application,
    settings: &Settings,
    eq_support: EqSupport,
) -> UiWidgets {
    let window = gtk::ApplicationWindow::builder()
        .application(app)
        .title("NexoraMusic")
        .default_width(1024)
        .default_height(640)
        .build();
    window.set_size_request(720, 520);
    window.set_widget_name("nexoramusic-window");
    window.add_css_class("nexora-window");

    let root = gtk::Box::new(gtk::Orientation::Vertical, 0);
    root.add_css_class("app-shell");

    let topbar = gtk::Box::new(gtk::Orientation::Horizontal, 12);
    topbar.add_css_class("topbar");
    let brand_mark = gtk::Label::new(Some("N"));
    brand_mark.add_css_class("brand-mark");
    let brand = gtk::Label::new(Some("NEXORA MUSIC"));
    brand.add_css_class("brand");
    topbar.append(&brand_mark);
    topbar.append(&brand);
    let menu = gio::Menu::new();
    for (title, entries) in [
        (
            "Файл",
            vec![
                ("Открыть файлы…  Ctrl+O", "app.open-files"),
                ("Добавить папку…", "app.add-folder"),
                ("Найти музыку на дисках…", "app.scan-volumes"),
                ("Выход  Ctrl+Q", "app.quit"),
            ],
        ),
        (
            "Медиатека",
            vec![
                ("Пересканировать  F5", "app.rescan"),
                ("Отменить сканирование", "app.cancel-scan"),
                ("Поиск  Ctrl+F", "app.search"),
            ],
        ),
        (
            "Воспроизведение",
            vec![
                ("Play / Pause  Space", "app.play-pause"),
                ("Стоп  S", "app.stop"),
                ("Предыдущий  Shift+←", "app.previous"),
                ("Следующий  Shift+→", "app.next"),
                ("Перемотка −5 с  ←", "app.seek-back"),
                ("Перемотка +5 с  →", "app.seek-forward"),
                ("Выключить звук  M", "app.mute"),
                ("Повторить режим", "app.repeat"),
                ("Перемешать", "app.shuffle"),
            ],
        ),
        (
            "Очередь",
            vec![
                ("Добавить выбранное в очередь", "app.queue-add-selected"),
                ("Очистить очередь", "app.clear-queue"),
                ("Удалить выбранное  Delete", "app.remove-selected"),
                ("Показать файл в папке", "app.show-in-folder"),
            ],
        ),
        (
            "Плейлисты",
            vec![
                ("Создать…", "app.new-playlist"),
                ("Импортировать M3U…", "app.import-playlist"),
                ("Экспортировать выбранный…", "app.export-playlist"),
            ],
        ),
        (
            "Вид",
            vec![
                ("Очередь", "app.view-queue"),
                ("Все треки", "app.view-tracks"),
                ("Папки", "app.view-folders"),
                ("Эквалайзер  E", "app.view-equalizer"),
                ("Сейчас играет", "app.view-now-playing"),
            ],
        ),
        (
            "Справка",
            vec![("О программе и диагностике", "app.about")],
        ),
    ] {
        let section = gio::Menu::new();
        for (label, action) in entries {
            section.append(Some(label), Some(action));
        }
        menu.append_submenu(Some(title), &section);
    }
    let menu_bar = gtk::PopoverMenuBar::from_model(Some(&menu));
    topbar.append(&menu_bar);
    let topbar_spacer = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    topbar_spacer.set_hexpand(true);
    topbar.append(&topbar_spacer);
    root.append(&topbar);

    let commandbar = gtk::Box::new(gtk::Orientation::Horizontal, 12);
    commandbar.add_css_class("commandbar");
    let search = gtk::SearchEntry::new();
    search.set_placeholder_text(Some("Поиск по трекам, исполнителям, альбомам и папкам"));
    search.set_hexpand(true);
    search.set_width_request(240);

    let open_button = gtk::Button::with_label("Открыть файлы");
    open_button.add_css_class("toolbar-button");
    open_button.set_tooltip_text(Some(
        "Открыть выбранные аудиофайлы и начать воспроизведение с первого",
    ));
    let folder_button = gtk::Button::with_label("Добавить папку");
    folder_button.add_css_class("accent-button");
    folder_button.set_tooltip_text(Some(
        "Добавить папку в медиатеку; сканирование выполняется в фоне",
    ));
    commandbar.append(&search);
    commandbar.append(&open_button);
    commandbar.append(&folder_button);
    root.append(&commandbar);

    let content = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    content.set_vexpand(true);

    let sidebar = gtk::Box::new(gtk::Orientation::Vertical, 7);
    sidebar.set_width_request(228);
    sidebar.add_css_class("sidebar");
    let section = gtk::Label::new(Some("ВАША МУЗЫКА"));
    section.add_css_class("section-label");
    section.set_xalign(0.0);
    section.set_margin_bottom(8);
    sidebar.append(&section);

    let queue_nav = nav_button("Очередь", "♫");
    queue_nav.add_css_class("active");
    let tracks_nav = nav_button("Все треки", "♪");
    let artists_nav = nav_button("Исполнители", "♙");
    let albums_nav = nav_button("Альбомы", "▤");
    let folders_nav = nav_button("Папки", "▱");
    let playlists_nav = nav_button("Плейлисты", "☷");
    let now_playing_nav = nav_button("Сейчас играет", "◉");
    let missing_nav = nav_button("Пропавшие файлы", "!");
    for button in [
        &queue_nav,
        &tracks_nav,
        &artists_nav,
        &albums_nav,
        &folders_nav,
        &playlists_nav,
        &now_playing_nav,
        &missing_nav,
    ] {
        sidebar.append(button);
    }

    let tools_section = gtk::Label::new(Some("ЗВУК"));
    tools_section.add_css_class("section-label");
    tools_section.set_xalign(0.0);
    tools_section.set_margin_top(14);
    tools_section.set_margin_bottom(6);
    sidebar.append(&tools_section);
    let eq_nav = nav_button("Эквалайзер", "≋");
    eq_nav.set_tooltip_text(Some(
        "10-полосный эквалайзер, предусиление и лимитер · клавиша E",
    ));
    sidebar.append(&eq_nav);

    let sidebar_spacer = gtk::Box::new(gtk::Orientation::Vertical, 0);
    sidebar_spacer.set_vexpand(true);
    sidebar.append(&sidebar_spacer);
    let rescan_button = gtk::Button::with_label("Пересканировать медиатеку");
    rescan_button.add_css_class("utility-button");
    let reset_button = gtk::Button::with_label("Сбросить настройки");
    reset_button.add_css_class("utility-button");
    sidebar.append(&rescan_button);
    sidebar.append(&reset_button);
    content.append(&sidebar);

    let main = gtk::Box::new(gtk::Orientation::Vertical, 12);
    main.set_hexpand(true);
    main.set_vexpand(true);
    main.set_margin_top(20);
    main.set_margin_start(28);
    main.set_margin_end(28);
    main.set_margin_bottom(12);

    let title_row = gtk::Box::new(gtk::Orientation::Horizontal, 12);
    title_row.set_valign(gtk::Align::Center);
    let heading = gtk::Label::new(Some("Очередь воспроизведения"));
    heading.add_css_class("page-title");
    heading.set_xalign(0.0);
    heading.set_hexpand(true);
    let sort_dropdown = gtk::DropDown::from_strings(&["Название", "Исполнитель", "Альбом"]);
    sort_dropdown.add_css_class("sort-control");
    sort_dropdown.set_tooltip_text(Some("Сортировка списка треков"));
    sort_dropdown.set_halign(gtk::Align::End);
    sort_dropdown.set_sensitive(false);
    title_row.append(&heading);
    title_row.append(&sort_dropdown);
    main.append(&title_row);

    let hint = gtk::Label::new(Some(
        "Локальная медиатека · оригиналы остаются на диске без изменений · DSP-эквалайзер по умолчанию выключен",
    ));
    hint.add_css_class("page-caption");
    hint.set_xalign(0.0);
    hint.set_wrap(true);
    main.append(&hint);

    let scan_row = gtk::Box::new(gtk::Orientation::Horizontal, 10);
    scan_row.add_css_class("scan-row");
    scan_row.set_visible(false);
    let scan_label = gtk::Label::new(None);
    scan_label.set_xalign(0.0);
    scan_label.set_hexpand(true);
    scan_label.set_ellipsize(gtk::pango::EllipsizeMode::Middle);
    scan_label.add_css_class("scan-label");
    let scan_cancel = gtk::Button::with_label("Отменить");
    scan_cancel.add_css_class("danger-button");
    scan_cancel.set_tooltip_text(Some("Остановить сканирование, сохранив текущую медиатеку"));
    scan_row.append(&scan_label);
    scan_row.append(&scan_cancel);
    main.append(&scan_row);

    let actions = gtk::Box::new(gtk::Orientation::Horizontal, 7);
    actions.add_css_class("library-actions");
    let create_playlist_button = gtk::Button::with_label("Новый плейлист");
    create_playlist_button.add_css_class("toolbar-button");
    let rename_playlist_button = gtk::Button::with_label("Переименовать");
    rename_playlist_button.add_css_class("toolbar-button");
    let delete_playlist_button = gtk::Button::with_label("Удалить плейлист");
    delete_playlist_button.add_css_class("danger-button");
    let add_list_button = gtk::Button::with_label("Добавить в плейлист");
    add_list_button.set_tooltip_text(Some(
        "Добавить выбранный трек или текущий список в открытый плейлист",
    ));
    add_list_button.add_css_class("toolbar-button");
    let move_up_button = gtk::Button::with_label("↑");
    move_up_button.set_tooltip_text(Some("Переместить вверх"));
    let move_down_button = gtk::Button::with_label("↓");
    move_down_button.set_tooltip_text(Some("Переместить вниз"));
    let remove_track_button = gtk::Button::with_label("Убрать трек");
    remove_track_button.add_css_class("danger-button");
    remove_track_button.set_tooltip_text(Some(
        "Убрать запись из текущего списка без удаления исходного аудиофайла",
    ));
    for button in [
        &create_playlist_button,
        &rename_playlist_button,
        &delete_playlist_button,
        &add_list_button,
        &move_up_button,
        &move_down_button,
        &remove_track_button,
    ] {
        actions.append(button);
    }

    let folders_actions = gtk::Box::new(gtk::Orientation::Horizontal, 10);
    folders_actions.add_css_class("library-actions");
    folders_actions.set_visible(false);
    let disks = gtk::Button::with_label("Найти музыку на дисках…");
    disks.add_css_class("toolbar-button");
    disks.set_tooltip_text(Some(
        "Показать локальные диски и точки монтирования, чтобы добавить их в медиатеку",
    ));
    let mp3_only = gtk::CheckButton::with_label("Только MP3");
    mp3_only.set_tooltip_text(Some(
        "Ограничить сканирование файлами .mp3 — быстрее на больших дисках",
    ));
    mp3_only.set_active(settings.mp3_only);
    folders_actions.append(&disks);
    folders_actions.append(&mp3_only);

    let library_area = gtk::Box::new(gtk::Orientation::Vertical, 10);
    library_area.set_vexpand(true);
    library_area.append(&actions);
    library_area.append(&folders_actions);

    let scroll = gtk::ScrolledWindow::builder()
        .hexpand(true)
        .vexpand(true)
        .build();
    scroll.add_css_class("library-scroll");
    let list = gtk::ListBox::new();
    list.set_selection_mode(gtk::SelectionMode::Single);
    list.add_css_class("track-list");
    scroll.set_child(Some(&list));
    library_area.append(&scroll);

    let (eq_panel, eq_widgets) = build_eq_panel(settings.eq.clone(), eq_support);

    let stack = gtk::Stack::new();
    stack.set_vexpand(true);
    stack.set_transition_type(gtk::StackTransitionType::None);
    stack.add_named(&library_area, Some("library"));
    stack.add_named(&eq_panel, Some("eq"));
    stack.set_visible_child_name("library");
    main.append(&stack);

    let status = gtk::Label::new(Some("Готово к воспроизведению"));
    status.add_css_class("status");
    status.set_xalign(0.0);
    status.set_wrap(true);
    main.append(&status);
    content.append(&main);
    root.append(&content);

    let playerbar = gtk::Box::new(gtk::Orientation::Vertical, 8);
    playerbar.add_css_class("player-bar");

    let cover_image = gtk::Picture::new();
    cover_image.set_size_request(54, 54);
    cover_image.set_can_shrink(true);
    let cover_fallback = gtk::Label::new(Some("♫"));
    cover_fallback.add_css_class("cover-placeholder");
    let cover_box = gtk::Overlay::new();
    cover_box.set_size_request(54, 54);
    cover_box.set_child(Some(&cover_image));
    cover_box.add_overlay(&cover_fallback);

    let now_picture = gtk::Picture::new();
    now_picture.set_size_request(300, 300);
    now_picture.set_can_shrink(true);
    let track_info = gtk::Box::new(gtk::Orientation::Vertical, 4);
    track_info.set_width_request(190);
    track_info.set_hexpand(false);
    let title = gtk::Label::new(Some("Ничего не играет"));
    title.set_xalign(0.0);
    title.set_ellipsize(gtk::pango::EllipsizeMode::End);
    title.add_css_class("track-title");
    let artist = gtk::Label::new(Some("Выберите аудиофайл"));
    artist.set_xalign(0.0);
    artist.set_ellipsize(gtk::pango::EllipsizeMode::End);
    artist.add_css_class("muted");
    track_info.append(&title);
    track_info.append(&artist);

    let prev = gtk::Button::with_label("|◀");
    prev.add_css_class("transport-button");
    prev.set_tooltip_text(Some("Предыдущий трек · Shift+←"));
    let play = gtk::Button::with_label("▶");
    play.add_css_class("play-button");
    play.set_tooltip_text(Some("Воспроизвести или приостановить · Space"));
    let stop = gtk::Button::with_label("■");
    stop.add_css_class("transport-button");
    stop.set_tooltip_text(Some("Остановить · S"));
    let next = gtk::Button::with_label("▶|");
    next.add_css_class("transport-button");
    next.set_tooltip_text(Some("Следующий трек · Shift+→"));
    let repeat = gtk::Button::with_label(settings.repeat.label());
    repeat.add_css_class("transport-button");
    repeat.set_tooltip_text(Some("Режим повтора"));
    let shuffle = gtk::ToggleButton::with_label("⤨");
    shuffle.add_css_class("shuffle-button");
    shuffle.set_active(settings.shuffle);
    shuffle.set_tooltip_text(Some("Случайное воспроизведение"));

    let transport = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    transport.add_css_class("transport-controls");
    transport.append(&prev);
    transport.append(&play);
    transport.append(&stop);
    transport.append(&next);
    transport.append(&repeat);
    transport.append(&shuffle);
    let player_top = gtk::Box::new(gtk::Orientation::Horizontal, 14);
    player_top.add_css_class("player-top");
    player_top.append(&cover_box);
    player_top.append(&track_info);
    let center_spacer = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    center_spacer.set_hexpand(true);
    player_top.append(&center_spacer);
    player_top.append(&transport);
    let right_spacer = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    right_spacer.set_hexpand(true);
    player_top.append(&right_spacer);

    let mute = gtk::ToggleButton::with_label("◖");
    mute.set_tooltip_text(Some("Выключить звук · M"));
    let volume = gtk::Scale::with_range(gtk::Orientation::Horizontal, 0.0, 1.0, 0.01);
    volume.set_value(settings.volume);
    volume.set_draw_value(false);
    volume.set_width_request(104);
    volume.set_tooltip_text(Some("Громкость"));
    let volume_group = gtk::Box::new(gtk::Orientation::Horizontal, 7);
    volume_group.add_css_class("volume-controls");
    volume_group.append(&mute);
    volume_group.append(&volume);
    player_top.append(&volume_group);

    let progress = gtk::Box::new(gtk::Orientation::Horizontal, 12);
    progress.add_css_class("progress-row");
    let time = gtk::Label::new(Some("—:— / —:—"));
    time.add_css_class("time-label");
    time.set_width_request(96);
    let seek = gtk::Scale::with_range(gtk::Orientation::Horizontal, 0.0, 1.0, 1.0);
    seek.set_hexpand(true);
    seek.set_draw_value(false);
    seek.set_sensitive(false);
    seek.add_css_class("seek-control");
    seek.set_tooltip_text(Some(
        "Перемотка: клик или перетаскивание; ←/→ — ±5 секунд",
    ));
    progress.append(&time);
    progress.append(&seek);
    playerbar.append(&player_top);
    playerbar.append(&progress);
    root.append(&playerbar);
    window.set_child(Some(&root));

    let track_menu = context_menu(&[
        ("Воспроизвести", "app.play-selected"),
        ("Добавить в очередь", "app.queue-add-selected"),
        ("Показать в папке", "app.show-in-folder"),
        ("Убрать из списка", "app.remove-selected"),
    ]);
    let group_menu = context_menu(&[
        ("Открыть папку в списке", "app.open-selected"),
        ("Сканировать эту папку", "app.scan-selected"),
        ("Включить/отключить источник", "app.toggle-source"),
        ("Убрать источник из медиатеки", "app.remove-source"),
        ("Показать в файловом менеджере", "app.show-in-folder"),
    ]);

    let css = gtk::CssProvider::new();
    css.load_from_data(include_str!("style.css"));
    if let Some(display) = gtk::gdk::Display::default() {
        gtk::style_context_add_provider_for_display(
            &display,
            &css,
            gtk::STYLE_PROVIDER_PRIORITY_APPLICATION,
        );
    }

    UiWidgets {
        window,
        stack,
        queue_nav,
        tracks_nav,
        artists_nav,
        albums_nav,
        folders_nav,
        playlists_nav,
        now_playing_nav,
        missing_nav,
        eq_nav,
        folder_button,
        rescan_button,
        open_button,
        reset_button,
        heading,
        search,
        sort_dropdown,
        actions,
        create_playlist_button,
        rename_playlist_button,
        delete_playlist_button,
        add_list_button,
        move_up_button,
        move_down_button,
        remove_track_button,
        list,
        scroll,
        status,
        cover_image,
        cover_fallback,
        now_picture,
        title,
        artist,
        prev,
        play,
        stop,
        next,
        repeat,
        shuffle,
        time,
        seek,
        volume,
        mute,
        eq: eq_widgets,
        scan: ScanWidgets {
            row: scan_row,
            label: scan_label,
            cancel: scan_cancel,
            folders_actions,
            disks,
            mp3_only,
        },
        track_menu,
        group_menu,
    }
}

fn context_menu(entries: &[(&str, &str)]) -> gtk::PopoverMenu {
    let model = gio::Menu::new();
    for (label, action) in entries {
        model.append(Some(label), Some(action));
    }
    gtk::PopoverMenu::from_model(Some(&model))
}

fn section_row(label: &str) -> gtk::Box {
    let row = gtk::Box::new(gtk::Orientation::Vertical, 6);
    row.add_css_class("eq-row");
    let caption = gtk::Label::new(Some(label));
    caption.add_css_class("eq-caption");
    caption.set_xalign(0.0);
    row.append(&caption);
    row
}

fn build_eq_panel(settings: EqSettings, support: EqSupport) -> (gtk::Box, EqWidgets) {
    let panel = gtk::Box::new(gtk::Orientation::Vertical, 10);
    panel.add_css_class("eq-panel");

    let header = gtk::Box::new(gtk::Orientation::Horizontal, 10);
    header.set_valign(gtk::Align::Center);
    let toggle = gtk::Switch::new();
    toggle.set_active(settings.enabled);
    toggle.set_valign(gtk::Align::Center);
    toggle.set_tooltip_text(Some(
        "Включить DSP. По умолчанию выключен: звук идёт напрямую, без обработки.",
    ));
    let state_label = gtk::Label::new(Some(if settings.enabled {
        "DSP включён"
    } else {
        "DSP выключен · bypass"
    }));
    state_label.add_css_class("eq-state");
    state_label.set_xalign(0.0);
    let header_spacer = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    header_spacer.set_hexpand(true);
    let preset = gtk::DropDown::from_strings(&eq::preset_names());
    preset.add_css_class("sort-control");
    preset.set_tooltip_text(Some("Пресеты эквалайзера"));
    preset.set_sensitive(support.engine_available());
    let flat = gtk::Button::with_label("Flat");
    flat.add_css_class("toolbar-button");
    flat.set_tooltip_text(Some("Сбросить все полосы и предусиление в 0 дБ"));
    flat.set_sensitive(support.engine_available());
    let slot_a = gtk::ToggleButton::with_label("A");
    slot_a.add_css_class("slot-button");
    slot_a.set_active(settings.active_slot == 0);
    slot_a.set_tooltip_text(Some("Слот A: сравнение двух настроек"));
    let slot_b = gtk::ToggleButton::with_label("B");
    slot_b.add_css_class("slot-button");
    slot_b.set_group(Some(&slot_a));
    slot_b.set_active(settings.active_slot == 1);
    slot_b.set_tooltip_text(Some("Слот B: вторая настройка для сравнения A/B"));
    header.append(&toggle);
    header.append(&state_label);
    header.append(&header_spacer);
    header.append(&slot_a);
    header.append(&slot_b);
    header.append(&preset);
    header.append(&flat);
    panel.append(&header);

    let engine_label = gtk::Label::new(Some(&support.describe()));
    engine_label.add_css_class("page-caption");
    engine_label.set_xalign(0.0);
    engine_label.set_wrap(true);
    panel.append(&engine_label);

    let bands = gtk::Box::new(gtk::Orientation::Horizontal, 4);
    bands.add_css_class("eq-bands");
    bands.set_homogeneous(true);
    let mut band_scales = Vec::with_capacity(BAND_FREQUENCIES_HZ.len());
    let mut band_values = Vec::with_capacity(BAND_FREQUENCIES_HZ.len());
    let curve = settings.curve();
    for (index, frequency) in BAND_FREQUENCIES_HZ.iter().enumerate() {
        let column = gtk::Box::new(gtk::Orientation::Vertical, 4);
        column.add_css_class("eq-band");
        column.set_hexpand(true);
        let value = gtk::Label::new(Some(&format_db(curve.bands[index])));
        value.add_css_class("eq-band-value");
        let scale = gtk::Scale::with_range(gtk::Orientation::Vertical, MIN_GAIN_DB, MAX_GAIN_DB, 0.5);
        scale.set_value(curve.bands[index]);
        scale.set_draw_value(false);
        scale.set_height_request(150);
        scale.set_inverted(false);
        scale.set_valign(gtk::Align::Center);
        scale.set_sensitive(support.engine_available());
        scale.set_tooltip_text(Some(&format!(
            "Полоса {} Гц: {} дБ",
            band_label(*frequency),
            format_db(curve.bands[index])
        )));
        let frequency_label = gtk::Label::new(Some(&band_label(*frequency)));
        frequency_label.add_css_class("eq-band-label");
        column.append(&value);
        column.append(&scale);
        column.append(&frequency_label);
        bands.append(&column);
        band_scales.push(scale);
        band_values.push(value);
    }
    panel.append(&bands);

    let preamp_row = section_row("Предусиление · Preamp");
    let preamp_line = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    preamp_line.set_valign(gtk::Align::Center);
    let preamp = gtk::Scale::with_range(
        gtk::Orientation::Horizontal,
        MIN_PREAMP_DB,
        MAX_PREAMP_DB,
        0.5,
    );
    preamp.set_value(curve.preamp_db);
    preamp.set_draw_value(false);
    preamp.set_hexpand(true);
    preamp.set_sensitive(support.engine_available());
    preamp.set_tooltip_text(Some(
        "Усиление до эквалайзера: отрицательные значения дают запас до клиппинга",
    ));
    let preamp_value = gtk::Label::new(Some(&format!("{} дБ", format_db(curve.preamp_db))));
    preamp_value.add_css_class("eq-value");
    preamp_value.set_width_request(72);
    let headroom = gtk::Label::new(None);
    headroom.add_css_class("eq-hint");
    headroom.set_xalign(0.0);
    preamp_line.append(&preamp);
    preamp_line.append(&preamp_value);
    preamp_row.append(&preamp_line);
    preamp_row.append(&headroom);
    panel.append(&preamp_row);

    let controls = gtk::Box::new(gtk::Orientation::Horizontal, 16);
    controls.add_css_class("eq-controls");
    controls.set_homogeneous(true);

    let q_row = section_row("Q-фактор / ширина полос");
    let q_line = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    q_line.set_valign(gtk::Align::Center);
    let q_scale = gtk::Scale::with_range(gtk::Orientation::Horizontal, MIN_Q, MAX_Q, 0.1);
    q_scale.set_value(curve.q);
    q_scale.set_draw_value(false);
    q_scale.set_hexpand(true);
    q_scale.set_sensitive(support.q_supported());
    if !support.q_supported() {
        q_row.set_tooltip_text(Some(
            "Движок не предоставляет параметрический эквалайзер: установите gst-plugins-good",
        ));
        q_scale.set_tooltip_text(Some("Недоступно для equalizer-10bands"));
    } else {
        q_scale.set_tooltip_text(Some(
            "Шире полоса — меньше Q. Значение 1.0 соответствует полосе шириной с центр",
        ));
    }
    let q_value = gtk::Label::new(Some(&format!("{:.2}", curve.q)));
    q_value.add_css_class("eq-value");
    q_value.set_width_request(48);
    q_line.append(&q_scale);
    q_line.append(&q_value);
    q_row.append(&q_line);
    if !support.q_supported() {
        let note = gtk::Label::new(Some("недоступно: движок с фиксированной шириной полос"));
        note.add_css_class("eq-hint");
        note.set_xalign(0.0);
        note.set_wrap(true);
        q_row.append(&note);
    }

    let limiter_row = section_row("Мягкий лимитер");
    let limiter_line = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    limiter_line.set_valign(gtk::Align::Center);
    let limiter = gtk::Switch::new();
    limiter.set_active(curve.limiter);
    limiter.set_sensitive(support.limiter);
    let limiter_threshold = gtk::Scale::with_range(
        gtk::Orientation::Horizontal,
        MIN_LIMITER_DB,
        MAX_LIMITER_DB,
        0.5,
    );
    limiter_threshold.set_value(curve.limiter_threshold_db);
    limiter_threshold.set_draw_value(false);
    limiter_threshold.set_hexpand(true);
    limiter_threshold.set_sensitive(support.limiter && curve.limiter);
    let limiter_value = gtk::Label::new(Some(&format!(
        "{} дБ",
        format_db(curve.limiter_threshold_db)
    )));
    limiter_value.add_css_class("eq-value");
    limiter_value.set_width_request(72);
    limiter_line.append(&limiter);
    limiter_line.append(&limiter_threshold);
    limiter_line.append(&limiter_value);
    limiter_row.append(&limiter_line);
    if !support.limiter {
        let note = gtk::Label::new(Some(
            "Лимитер недоступен: в системе нет элемента audiodynamic",
        ));
        note.add_css_class("eq-hint");
        note.set_xalign(0.0);
        note.set_wrap(true);
        limiter_row.append(&note);
    }

    controls.append(&q_row);
    controls.append(&limiter_row);
    panel.append(&controls);

    let meter_row = section_row("Выходной уровень");
    let meter_line = gtk::Box::new(gtk::Orientation::Horizontal, 10);
    meter_line.set_valign(gtk::Align::Center);
    let meter = gtk::LevelBar::new();
    meter.set_min_value(0.0);
    meter.set_max_value(1.0);
    meter.set_value(0.0);
    meter.set_hexpand(true);
    meter.add_css_class("level-meter");
    let peak = gtk::Label::new(Some("Пик: —"));
    peak.add_css_class("eq-value");
    peak.set_width_request(110);
    let clip = gtk::Label::new(Some("CLIP"));
    clip.add_css_class("clip-led");
    clip.set_visible(false);
    meter_line.append(&meter);
    meter_line.append(&peak);
    meter_line.append(&clip);
    meter_row.append(&meter_line);
    let meter_note = gtk::Label::new(Some(if support.meter {
        "Индикатор работает по реальному пику после DSP и лимитера"
    } else {
        "Измеритель недоступен: показан только расчётный запас по усилению"
    }));
    meter_note.add_css_class("eq-hint");
    meter_note.set_xalign(0.0);
    meter_note.set_wrap(true);
    meter_row.append(&meter_note);
    panel.append(&meter_row);

    (
        panel,
        EqWidgets {
            toggle,
            state_label,
            engine_label,
            preset,
            flat,
            slot_a,
            slot_b,
            band_scales,
            band_values,
            preamp,
            preamp_value,
            headroom,
            q_scale,
            q_value,
            limiter,
            limiter_threshold,
            limiter_value,
            meter,
            peak,
            clip,
        },
    )
}

fn nav_button(title: &str, symbol: &str) -> gtk::Button {
    let button = gtk::Button::with_label(&format!("{symbol}   {title}"));
    button.add_css_class("nav-button");
    button.set_halign(gtk::Align::Fill);
    button
}
