use gtk::prelude::*;

pub(crate) struct UiWidgets {
    pub(crate) window: gtk::ApplicationWindow,
    pub(crate) queue_nav: gtk::Button,
    pub(crate) tracks_nav: gtk::Button,
    pub(crate) artists_nav: gtk::Button,
    pub(crate) albums_nav: gtk::Button,
    pub(crate) folders_nav: gtk::Button,
    pub(crate) playlists_nav: gtk::Button,
    pub(crate) now_playing_nav: gtk::Button,
    pub(crate) missing_nav: gtk::Button,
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
}

pub(crate) fn build(
    app: &gtk::Application,
    initial_volume: f64,
    repeat_label: &str,
    shuffle_enabled: bool,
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
                ("Выход  Ctrl+Q", "app.quit"),
            ],
        ),
        (
            "Медиатека",
            vec![
                ("Пересканировать  F5", "app.rescan"),
                ("Поиск  Ctrl+F", "app.search"),
            ],
        ),
        (
            "Воспроизведение",
            vec![
                ("Play / Pause  Space", "app.play-pause"),
                ("Стоп  S", "app.stop"),
                ("Предыдущий  Ctrl+←", "app.previous"),
                ("Следующий  Ctrl+→", "app.next"),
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
                ("Сейчас играет", "app.view-now-playing"),
            ],
        ),
        ("Справка", vec![("О программе и диагностике", "app.about")]),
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
    search.set_placeholder_text(Some("Поиск по трекам, исполнителям и альбомам"));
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

    let main = gtk::Box::new(gtk::Orientation::Vertical, 14);
    main.set_hexpand(true);
    main.set_vexpand(true);
    main.set_margin_top(24);
    main.set_margin_start(28);
    main.set_margin_end(28);
    main.set_margin_bottom(14);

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
        "Локальная медиатека · оригиналы остаются на диске без изменений",
    ));
    hint.add_css_class("page-caption");
    hint.set_xalign(0.0);
    hint.set_wrap(true);
    main.append(&hint);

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
    main.append(&actions);

    let scroll = gtk::ScrolledWindow::builder()
        .hexpand(true)
        .vexpand(true)
        .build();
    scroll.add_css_class("library-scroll");
    let list = gtk::ListBox::new();
    list.set_selection_mode(gtk::SelectionMode::Single);
    list.add_css_class("track-list");
    scroll.set_child(Some(&list));
    main.append(&scroll);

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
    prev.set_tooltip_text(Some("Предыдущий трек · Ctrl+←"));
    let play = gtk::Button::with_label("▶");
    play.add_css_class("play-button");
    play.set_tooltip_text(Some("Воспроизвести или приостановить · Space"));
    let stop = gtk::Button::with_label("■");
    stop.add_css_class("transport-button");
    stop.set_tooltip_text(Some("Остановить · S"));
    let next = gtk::Button::with_label("▶|");
    next.add_css_class("transport-button");
    next.set_tooltip_text(Some("Следующий трек · Ctrl+→"));
    let repeat = gtk::Button::with_label(repeat_label);
    repeat.add_css_class("transport-button");
    repeat.set_tooltip_text(Some("Режим повтора"));
    let shuffle = gtk::ToggleButton::with_label("⤨");
    shuffle.add_css_class("shuffle-button");
    shuffle.set_active(shuffle_enabled);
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
    mute.set_tooltip_text(Some("Выключить звук"));
    let volume = gtk::Scale::with_range(gtk::Orientation::Horizontal, 0.0, 1.0, 0.01);
    volume.set_value(initial_volume);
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
    progress.append(&time);
    progress.append(&seek);
    playerbar.append(&player_top);
    playerbar.append(&progress);
    root.append(&playerbar);
    window.set_child(Some(&root));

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
        queue_nav,
        tracks_nav,
        artists_nav,
        albums_nav,
        folders_nav,
        playlists_nav,
        now_playing_nav,
        missing_nav,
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
    }
}

fn nav_button(title: &str, symbol: &str) -> gtk::Button {
    let button = gtk::Button::with_label(&format!("{symbol}   {title}"));
    button.add_css_class("nav-button");
    button.set_halign(gtk::Align::Fill);
    button
}
