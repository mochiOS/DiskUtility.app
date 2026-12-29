use appcore::viewkit::theme::component_metrics::storage as ui_size;
use appcore::viewkit::theme::SpacingTokens as UiSpacing;
use crate::model::{self, Id, InventoryIssue, Kind, Model, Node};
use appcore::localization::Language;
use appcore::prelude::*;
use appcore::viewkit::event::{EventContext, EventResult, ViewEvent};
use appcore::viewkit::view::{Constraints, MeasureContext, PaintContext};
use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::rc::Rc;
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::time::{Duration, Instant};

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Action {
    Select(Id),
    Show(Id),
    Toggle(Id),
    Refresh,
    Back,
    Mount,
    Partition,
    Erase,
}
use appcore::storage::{ReadOnlyReason, Snapshot};

struct Inventory {
    snapshot: Snapshot,
    reasons: BTreeMap<Id, ReadOnlyReason>,
}

impl Inventory {
    fn load() -> appcore::Result<Self> {
        let observation = appcore::storage::inventory_observation()?;
        let mut reasons = BTreeMap::new();
        for entry in &observation.snapshot.entries {
            if entry.kind == appcore::storage::Kind::Volume && entry.read_only == Some(true) {
                if let Ok(reason) = observation.read_only_reason(entry.id) {
                    reasons.insert(entry.id, reason);
                }
            }
        }
        Ok(Self { snapshot: observation.snapshot, reasons })
    }
}

struct Core {
    language: Language,
    model: RefCell<Model>,
    receiver: RefCell<Option<Receiver<appcore::Result<Inventory>>>>,
    reasons: RefCell<BTreeMap<Id, ReadOnlyReason>>,
    pending: Rc<Cell<Option<Action>>>,
    buttons: RefCell<BTreeMap<Action, ButtonInteractionState>>,
    toolbar: ActionToolbarState<Action>,
    tree_scroll: ScrollState,
    detail_scroll: ScrollState,
}
impl Core {
    fn text<'a>(&self, english: &'a str, japanese: &'a str) -> &'a str {
        self.language.text(english, japanese)
    }

    fn kind_label(&self, kind: Kind) -> &'static str {
        match kind {
            Kind::Disk => self.text("Disk", "ディスク"),
            Kind::Partition => self.text("Partition", "パーティション"),
            Kind::Volume => self.text("Volume", "ボリューム"),
            Kind::Unallocated => self.text("Outside partitions", "パーティション外"),
        }
    }

    fn node_name<'a>(&self, node: &'a Node) -> &'a str {
        if node.kind == Kind::Unallocated && self.language == Language::Japanese {
            self.kind_label(Kind::Unallocated)
        } else {
            &node.name
        }
    }

    fn issue_text(&self, issue: InventoryIssue) -> &'static str {
        match issue {
            InventoryIssue::Unavailable => self.text(
                "Disk information is currently unavailable. Try Refresh again.",
                "ディスク情報を取得できません。再読み込みしてください。",
            ),
            InventoryIssue::UnsupportedPlatform => self.text(
                "Live disk inspection is available on mochiOS. Enable sample disks to preview this interface on Linux.",
                "実際のディスクの検査はmochiOSで利用できます。Linuxで画面を確認するにはサンプルディスクを有効にしてください。",
            ),
            InventoryIssue::AccessDenied => self.text(
                "Access to disk information was denied.",
                "ディスク情報へのアクセスが拒否されました。",
            ),
            InventoryIssue::RefreshFailed => self.text(
                "Disk information could not be refreshed. Try Refresh again.",
                "ディスク情報を更新できませんでした。再読み込みしてください。",
            ),
        }
    }

    fn interaction(&self, action: Action) -> ButtonInteractionState {
        self.buttons.borrow_mut().entry(action).or_default().clone()
    }
    fn button(&self, label: &str, action: Action) -> Button {
        let interaction = self.interaction(action);
        let pending = self.pending.clone();
        Button::with_interaction_and_label(interaction, label)
            .size(ButtonSize::Small)
            .style(ButtonStyle::Ghost)
            .on_click(move || pending.set(Some(action)))
    }
    fn row(&self, label: &str, id: Id) -> ListRow {
        let pending = self.pending.clone();
        ListRow::with_interaction(self.interaction(Action::Show(id)), label)
            .on_select(move || pending.set(Some(Action::Show(id))))
    }
    fn apply(&self) -> bool {
        let Some(action) = self.pending.take() else {
            return false;
        };
        if action == Action::Refresh && !self.model.borrow().preview {
            self.start_refresh();
            return true;
        }
        let mut m = self.model.borrow_mut();
        match action {
            Action::Select(id) | Action::Show(id) => {
                if m.select(id) {
                    self.detail_scroll.reset();
                }
            }
            Action::Toggle(id) => m.toggle(id),
            Action::Back => m.detail_open = false,
            Action::Refresh => m.refresh(),
            Action::Mount | Action::Partition | Action::Erase => {}
        }
        true
    }
    fn start_refresh(&self) {
        if self.receiver.borrow().is_some() {
            return;
        }
        self.model.borrow_mut().loading = true;
        let (sender, receiver) = mpsc::sync_channel(1);
        match std::thread::Builder::new()
            .name("disk-inventory".into())
            .spawn(move || {
                let _ = sender.send(Inventory::load());
            }) {
            Ok(_) => *self.receiver.borrow_mut() = Some(receiver),
            Err(_) => self
                .model
                .borrow_mut()
                .load_failed(appcore::Error::System(5)),
        }
    }
    fn poll(&self) {
        let result = self
            .receiver
            .borrow()
            .as_ref()
            .map(|receiver| receiver.try_recv());
        match result {
            Some(Ok(result)) => {
                self.receiver.borrow_mut().take();
                match result {
                    Ok(inventory) => {
                        self.reasons.replace(inventory.reasons);
                        self.model.borrow_mut().apply_snapshot(inventory.snapshot);
                    }
                    Err(error) => self.model.borrow_mut().load_failed(error),
                }
            }
            Some(Err(TryRecvError::Disconnected)) => {
                self.receiver.borrow_mut().take();
                self.model
                    .borrow_mut()
                    .load_failed(appcore::Error::System(5));
            }
            _ => {}
        }
    }
    fn tree(self: &Rc<Self>) -> Scroll {
        Scroll::new(self.tree_scroll.clone()).content(Tree(self.clone()))
    }
    fn detail(self: &Rc<Self>) -> Scroll {
        Scroll::new(self.detail_scroll.clone()).content(Detail(self.clone()))
    }
}
#[derive(Clone)]
pub struct DiskView {
    core: Rc<Core>,
}
fn rect(x: f32, y: f32, w: f32, h: f32) -> Rect {
    Rect::new(x, y, w.max(0.0), h.max(0.0))
}
fn fill(b: Rect, color: Color, c: &mut PaintContext<'_>) {
    Rectangle::new()
        .color(RectangleColor::Custom(color))
        .paint(b, c);
}
impl DiskView {
    pub fn window_title(&self) -> &'static str {
        self.core.text("Disk Utility", "ディスクユーティリティ")
    }

    pub fn new() -> Self {
        let view = Self::with_model(Model::new(), Language::current());
        if !view.core.model.borrow().preview {
            view.core.start_refresh();
        }
        view
    }
    fn with_model(model: Model, language: Language) -> Self {
        Self {
            core: Rc::new(Core {
                language,
                model: RefCell::new(model),
                receiver: RefCell::new(None),
                reasons: RefCell::new(BTreeMap::new()),
                pending: Rc::new(Cell::new(None)),
                buttons: RefCell::new(BTreeMap::new()),
                toolbar: ActionToolbarState::new(),
                tree_scroll: ScrollState::new(),
                detail_scroll: ScrollState::new(),
            }),
        }
    }
    fn toolbar(&self, compact_detail: bool) -> Toolbar<ActionToolbar<Action>> {
        let m = self.core.model.borrow();
        let mut actions =
            ActionToolbar::new(self.core.toolbar.clone()).context_key(m.selected.unwrap_or(0));
        if !compact_detail {
            actions = actions.title(self.window_title());
        }
        if compact_detail {
            actions = actions.leading(
                Action::Back,
                self.core
                    .button(self.core.text("Disks", "ディスク一覧"), Action::Back)
                    .leading_symbol(SymbolName::ChevronLeft),
            );
        }
        actions = actions.trailing(
            Action::Refresh,
            self.core
                .button(self.core.text("Refresh", "再読み込み"), Action::Refresh)
                .leading_symbol(SymbolName::Refresh)
                .enabled(!m.loading),
        );
        // These actions remain unavailable until the storage owner supports them.
        let mounted = m
            .selected
            .and_then(|id| m.node(id))
            .is_some_and(|n| n.mount.is_some());
        for (action, label) in [
            (Action::Mount, if mounted { self.core.text("Unmount", "マウント解除") } else { self.core.text("Mount", "マウント") }),
            (Action::Partition, self.core.text("Partition", "パーティション")),
            (Action::Erase, self.core.text("Erase", "消去")),
        ] {
            actions = actions.trailing(action, self.core.button(label, action).enabled(false));
        }
        Toolbar::new(actions)
    }

    fn content(&self, width: f32, theme: &Theme) -> VStack {
        let m = self.core.model.borrow();
        let compact_detail = width < theme.layout.content_max_width && m.detail_open;
        let error = m.error.map(|issue| self.core.issue_text(issue));
        let body: Box<dyn View> = if m.nodes.is_empty() {
            Box::new(
                Surface::pane().content(ContentArea::pane(
                    VStack::new()
                        .alignment(StackAlignment::Stretch)
                        .gap(StackGap::Medium)
                        .child(Text::styled(
                            if m.loading {
                                self.core.text("Loading disks…", "ディスクを読み込み中…")
                            } else if m.error.is_some() {
                                self.core.text("Disk information unavailable", "ディスク情報を取得できません")
                            } else {
                                self.core.text("No disks found", "ディスクが見つかりません")
                            },
                            TextRole::TitleSmall,
                        ))
                        .child(
                            Text::body(error.unwrap_or(if m.loading {
                                self.core.text("Reading disk and mounted-volume information.", "ディスクとマウント済みボリュームの情報を読み込んでいます。")
                            } else {
                                self.core.text("No storage devices or mounted volumes were reported.", "ストレージ機器やマウント済みボリュームが見つかりませんでした。")
                            }))
                            .color(theme.colors.text_secondary),
                        ),
                )),
            )
        } else if width >= theme.layout.content_max_width {
            Box::new(
                NavigationSplitView::new(self.core.tree(), self.core.detail())
                    .flexible_sidebar(
                        theme.layout.navigation_sidebar_width,
                        theme.layout.navigation_sidebar_width + theme.controls.small_height * 2.0,
                        theme.layout.navigation_sidebar_width + theme.controls.small_height * 4.0,
                    )
                    .minimum_detail_width(ui_size::DETAIL_MIN)
                    .shows_divider(false),
            )
        } else if compact_detail {
            Box::new(Surface::pane().content(self.core.detail()))
        } else {
            Box::new(
                Surface::sidebar().content(
                    Padding::symmetric(theme.spacing.medium, theme.spacing.large)
                        .content(self.core.tree()),
                ),
            )
        };
        let status = if m.preview {
            self.core.text("Preview · Sample disks. Disk changes are disabled.", "プレビュー · サンプルディスクです。変更操作は無効です。")
        } else if m.loading {
            if m.nodes.is_empty() {
                self.core.text("Reading disk information…", "ディスク情報を読み込み中…")
            } else {
                self.core.text("Refreshing… Displayed information may be out of date.", "更新中… 表示は更新前の情報です。")
            }
        } else if let Some(error) = error {
            if m.nodes.is_empty() {
                error
            } else {
                self.core.text("Refresh failed. Displayed information is out of date; try Refresh again.", "更新できませんでした。表示は更新前の情報です。再読み込みしてください。")
            }
        } else if m.partial {
            self.core.text("Some disk details are unavailable. Available disk and mounted-volume information is shown.", "一部のディスク情報を取得できなかったため、確認できたディスクとボリュームの情報を表示しています。")
        } else {
            self.core.text("Read-only disk inspection.", "ディスク情報の参照専用です。")
        };
        VStack::new()
            .alignment(StackAlignment::Stretch)
            .gap(StackGap::None)
            .child(self.toolbar(compact_detail))
            .child(body.layout().flex_grow(1.0).flex_shrink(1.0))
            .child(
                Surface::sidebar()
                    .content(
                        Padding::symmetric(theme.spacing.extra_large, theme.spacing.small)
                            .content(Text::caption(status).color(theme.colors.text_secondary)),
                    )
                    .layout()
                    .flex_shrink(0.0),
            )
    }
}
impl View for DiskView {
    fn measure(&self, c: Constraints, _: &mut MeasureContext<'_>) -> Size {
        c.constrain(c.maximum)
    }
    fn paint(&self, b: Rect, c: &mut PaintContext<'_>) {
        self.core.poll();
        if self.core.model.borrow().loading {
            c.request_redraw_in_at(b, Instant::now() + Duration::from_millis(80));
        }
        Surface::app()
            .content(self.content(b.size.width, c.theme))
            .paint(b, c);
    }
    fn handle_event(&self, b: Rect, e: &ViewEvent, c: &mut EventContext<'_>) -> EventResult {
        if b.size.width < c.theme().layout.content_max_width
            && self.core.model.borrow().detail_open
            && matches!(
                e,
                ViewEvent::KeyPressed {
                    key: appcore::viewkit::platform::Key::Escape,
                    ..
                }
            )
        {
            self.core.pending.set(Some(Action::Back));
        }
        let result = Surface::app()
            .content(self.content(b.size.width, c.theme()))
            .handle_event(b, e, c);
        if self.core.apply() {
            c.request_redraw_in(b);
            EventResult::Consumed
        } else {
            result
        }
    }
}

struct Tree(Rc<Core>);
impl Tree {
    fn content(&self, theme: &Theme) -> VStack {
        let m = self.0.model.borrow();
        let mut stack = VStack::new()
            .alignment(StackAlignment::Stretch)
            .gap(StackGap::ExtraSmall);
        for (id, depth) in m.visible() {
            let n = m.node(id).unwrap();
            let name = self.0.node_name(n);
            let children = m.children(id).next().is_some();
            let mut row = HStack::new()
                .alignment(StackAlignment::Center)
                .gap(StackGap::None);
            let disclosure_width = theme.controls.small_height;
            if children {
                row = row.child(
                    self.0
                        .button("", Action::Toggle(id))
                        .leading_symbol(if m.expanded.contains(&id) {
                            SymbolName::ChevronDown
                        } else {
                            SymbolName::ChevronRight
                        })
                        .accessibility_label(match (self.0.language, m.expanded.contains(&id)) {
                            (Language::English, true) => format!("Collapse {name}"),
                            (Language::English, false) => format!("Expand {name}"),
                            (Language::Japanese, true) => format!("{name}を折りたたむ"),
                            (Language::Japanese, false) => format!("{name}を展開"),
                        })
                        .frame(disclosure_width, disclosure_width),
                );
            } else {
                row = row.child(
                    Spacer::new()
                        .into_stack_child()
                        .width(disclosure_width)
                        .flex_grow(0.0),
                );
            }
            let pending = self.0.pending.clone();
            let mut selection =
                SidebarItem::with_interaction(self.0.interaction(Action::Select(id)), name)
                    .reserve_symbol_space()
                    .selected(m.selected == Some(id))
                    .on_select(move || pending.set(Some(Action::Select(id))));
            selection = match n.kind {
                Kind::Disk => selection.symbol(SymbolName::Internaldrive),
                Kind::Volume => selection.symbol(SymbolName::Folder),
                _ => selection,
            };
            row = row.child(selection.layout().flex_grow(1.0));
            stack = stack.child(
                Padding::only(
                    if depth == 0 { theme.spacing.small } else { 0.0 },
                    0.0,
                    0.0,
                    depth as f32 * theme.spacing.medium,
                )
                .content(row)
                .layout()
                .flex_shrink(0.0),
            );
        }
        stack
    }
}
impl View for Tree {
    fn measure(&self, c: Constraints, ctx: &mut MeasureContext<'_>) -> Size {
        self.content(ctx.theme).measure(c, ctx)
    }
    fn paint(&self, b: Rect, c: &mut PaintContext<'_>) {
        self.content(c.theme).paint(b, c);
    }
    fn handle_event(&self, b: Rect, e: &ViewEvent, c: &mut EventContext<'_>) -> EventResult {
        self.content(c.theme()).handle_event(b, e, c)
    }
}
struct Detail(Rc<Core>);
fn info(label: &str, value: impl Into<String>) -> SettingsRow {
    settings_value(label, "", value).compact()
}
impl Detail {
    fn access_row(&self, n: &Node, preview: bool) -> SettingsRow {
        info(self.0.text("Access", "アクセス"), match n.read_only {
            Some(true) => self.0.text("Read-only", "読み取り専用"),
            Some(false) if preview => self.0.text("Read/write (sample)", "読み書き可能（サンプル）"),
            Some(false) => self.0.text("Read/write", "読み書き可能"),
            None => self.0.text("Unknown", "不明"),
        })
    }

    fn read_only_guidance(&self, reason: Option<ReadOnlyReason>) -> (&'static str, Option<&'static str>) {
        use ReadOnlyReason::*;
        let title = self.0.text("Read-only", "読み取り専用");
        match reason {
            Some(Policy) => (title, None),
            Some(Unclean) => (
                self.0.text("Read-only · Check required", "読み取り専用 · 検査が必要です"),
                Some(self.0.text(
                    "Writes may have been interrupted. Copy important files to another drive, then check this volume from another system.",
                    "書き込みが中断された可能性があります。大切なファイルを別のドライブにコピーしてから、別の環境でこの領域を検査してください。",
                )),
            ),
            Some(Errors) => (
                self.0.text("Read-only · File system errors", "読み取り専用 · ファイルシステムにエラーがあります"),
                Some(self.0.text(
                    "Copy important files to another drive before repairing this volume from another system.",
                    "読み出せるファイルを別のドライブにコピーしてから、別の環境でこの領域を修復してください。",
                )),
            ),
            Some(Recovery) => (
                self.0.text("Read-only · Recovery pending", "読み取り専用 · 復旧が完了していません"),
                Some(self.0.text(
                    "Copy important files to another drive, then check this volume from another system.",
                    "大切なファイルを別のドライブにコピーしてから、別の環境でこの領域を検査してください。",
                )),
            ),
            Some(Unsupported) => (title, Some(self.0.text(
                "This file system uses features or states that mochiOS cannot safely modify.",
                "このファイルシステムの機能または状態には、mochiOSから安全に書き込めません。",
            ))),
            Some(SyncUnavailable) => (
                self.0.text("Read-only · Storage I/O failure", "読み取り専用 · ディスクの読み書きに失敗しました"),
                Some(self.0.text(
                    "Save any unfinished work to another drive. Then check this drive and its connection.",
                    "作業中のファイルは別のドライブに保存し、このドライブと接続を確認してください。",
                )),
            ),
            None => (title, Some(self.0.text(
                "The reason is unavailable. Refresh to check again.",
                "読み取り専用の理由を取得できませんでした。再読み込みで再確認できます。",
            ))),
        }
    }

    fn content(&self, theme: &Theme) -> ContentArea<VStack> {
        let m = self.0.model.borrow();
        let mut stack = VStack::new()
            .alignment(StackAlignment::Stretch)
            .gap(StackGap::Medium);
        let Some(n) = m.selected.and_then(|id| m.node(id)) else {
            return ContentArea::pane(stack.child(Text::label(self.0.text("Select a disk or volume", "ディスクまたはボリュームを選択"))));
        };
        let incomplete = n.kind == Kind::Disk && n.bytes == 0;
        let subtitle = if incomplete {
            self.0.text("Disk · Capacity unknown", "ディスク · 容量不明").to_owned()
        } else {
            format!("{} · {}", self.0.kind_label(n.kind), model::bytes(n.bytes))
        };
        stack = stack
            .child(Text::styled(self.0.node_name(n), TextRole::TitleMedium))
            .child(
                Text::caption(subtitle)
                    .color(theme.colors.text_secondary),
            );
        let volume = n.kind == Kind::Volume;
        let stale = m.loading || m.error.is_some();
        if volume || (stale && n.kind != Kind::Unallocated) {
            if stale {
                let status = if m.loading {
                    self.0.text("Checking access…", "アクセス状態を確認中…")
                } else {
                    self.0.text(
                        "Access could not be checked. Refresh to see the current status.",
                        "アクセス状態を確認できません。再読み込みしてください。",
                    )
                };
                stack = stack.child(Text::label(status));
            } else if n.read_only == Some(true) {
                let reason = self.0.reasons.borrow().get(&n.id).copied();
                let (title, advice) = self.read_only_guidance(reason);
                stack = stack.child(Text::label(title));
                if let Some(advice) = advice {
                    stack = stack.child(Text::body(advice));
                }
            } else {
                stack = stack.child(self.access_row(n, m.preview));
            }
            stack = stack.child(Divider::new());
        }
        if n.kind == Kind::Disk {
            if m.children(n.id).next().is_none() {
                stack = stack.child(Text::body(self.0.text(
                    "Partition information is unavailable. Free space cannot be determined.",
                    "パーティション情報を取得できないため、空き容量は不明です。",
                )));
            } else {
                if !m.has_partition_map(n) {
                    stack = stack
                        .child(Text::body(self.0.text(
                            "Only confirmed partitions are shown. Other areas, including boot partitions, may be present.",
                            "確認できたパーティションだけを表示しています。起動用など、ほかの領域が存在する場合があります。",
                        )));
                } else {
                    stack = stack.child(Text::label(self.0.text("Partition layout", "パーティション構成"))).child(
                        PartitionMap {
                            core: self.0.clone(),
                            disk: n.id,
                        }
                        .layout()
                        .height(theme.layout.settings_row_height),
                    );
                }
                let mut partitions = List::new();
                for part in m.children(n.id) {
                    partitions = partitions.row(
                        self.0
                            .row(self.0.node_name(part), part.id)
                            .trailing(model::bytes(part.bytes))
                            .layout()
                            .height(theme.layout.settings_row_height)
                            .flex_shrink(0.0),
                    );
                }
                stack = stack.child(partitions);
            }
            stack = stack
                .child(Divider::new())
                .child(info(
                    self.0.text("Connection", "接続"),
                    match n.removable {
                        Some(true) => self.0.text("Removable", "取り外し可能"),
                        Some(false) => self.0.text("Internal", "内蔵"),
                        None => self.0.text("Unknown", "不明"),
                    },
                ))
                .child(info(
                    self.0.text("Partition map", "パーティション方式"),
                    if m.preview {
                        self.0.text("GPT (sample)", "GPT（サンプル）")
                    } else {
                        n.format.as_deref().unwrap_or(self.0.text("Unknown", "不明"))
                    },
                ));
        }
        if n.kind == Kind::Volume {
            stack = stack.child(Text::label(self.0.text("Storage usage", "ストレージの使用状況")));
            if let (Some(used), Some(free)) = (n.used, n.free()) {
                stack = stack
                    .child(
                        ProgressBar::new(if n.bytes == 0 {
                            0.0
                        } else {
                            used as f32 / n.bytes as f32
                        })
                        .accessibility_label(self.0.text("Storage usage", "ストレージの使用状況")),
                    )
                    .child(info(self.0.text("Used", "使用済み"), model::bytes(used)))
                    .child(info(self.0.text("Available", "空き容量"), model::bytes(free)));
            } else {
                stack = stack.child(Text::body(self.0.text("Usage unavailable", "使用状況を取得できません")));
            }
            stack = stack
                .child(Divider::new())
                .child(info(
                    self.0.text("File system", "ファイルシステム"),
                    n.format.as_deref().unwrap_or(self.0.text("Unknown", "不明")),
                ))
                .child(info(
                    self.0.text("Mount point", "マウント先"),
                    n.mount.as_deref().unwrap_or(self.0.text("Not mounted", "マウントされていません")),
                ));
        }
        if n.kind == Kind::Unallocated {
            stack = stack.child(Text::body(self.0.text("This space is outside the disk's partitions. It may include partition-table metadata.", "パーティション外の領域です。パーティションテーブルの管理情報を含む場合があります。")));
        }
        if n.kind == Kind::Partition {
            let volume = m.children(n.id).find(|node| node.kind == Kind::Volume);
            stack = stack
                .child(info(
                    self.0.text("File system", "ファイルシステム"),
                    volume
                        .and_then(|node| node.format.as_deref())
                        .unwrap_or(self.0.text("Unknown", "不明")),
                ))
                .child(info(
                    self.0.text("Mount point", "マウント先"),
                    volume
                        .and_then(|node| node.mount.as_deref())
                        .unwrap_or(if m.preview { self.0.text("Not mounted", "マウントされていません") } else { self.0.text("Unknown", "不明") }),
                ))
                .child(Text::label(self.0.text("Volumes", "ボリューム")));
            if volume.is_none() {
                stack = stack.child(Text::body(
                    self.0.text("Mount and file system information is unavailable.", "マウント先とファイルシステムの情報を取得できません。"),
                ));
            }
            let mut volumes = List::new();
            for volume in m.children(n.id) {
                volumes = volumes.row(
                    self.0
                        .row(&volume.name, volume.id)
                        .icon(SymbolName::Folder)
                        .layout()
                        .height(theme.layout.settings_row_height)
                        .flex_shrink(0.0),
                );
            }
            stack = stack.child(volumes);
        }
        if !incomplete && (!volume || n.capacity_from_partition_map) {
            stack = stack.child(info(
                if n.capacity_from_partition_map {
                    self.0.text("GPT capacity", "GPT上の容量")
                } else {
                    self.0.text("Capacity", "容量")
                },
                model::bytes(n.bytes),
            ));
        }
        if n.capacity_from_partition_map {
            stack = stack.child(
                Text::caption(
                    self.0.text("Capacity reported by the partition table; hardware capacity is unavailable.", "パーティションテーブルに記載された容量です。機器そのものの容量を取得できません。"),
                )
                .color(theme.colors.text_secondary),
            );
        }
        if !volume && !stale && n.kind != Kind::Unallocated {
            stack = stack.child(self.access_row(n, m.preview));
        }
        if let Some(start) = n.start_sector {
            stack = stack.child(info(self.0.text("First sector", "開始セクター"), start.to_string()));
        }
        if let Some(sector_bytes) = n.sector_bytes {
            stack = stack.child(info(self.0.text("Sector size", "セクターサイズ"), match self.0.language {
                    Language::English => format!("{sector_bytes} bytes"),
                    Language::Japanese => format!("{sector_bytes}バイト"),
                }));
        }
        if let Some(disk) = m.disk_for(n.id).filter(|d| d.id != n.id) {
            stack = stack.child(info(self.0.text("Disk", "ディスク"), &disk.name));
        }
        stack = stack
            .child(Divider::new())
            .child(Text::label(self.0.text("Disk management", "ディスク管理")))
            .child(
                Text::caption(
                    self.0.text("Mounting, erasing and partition editing are not available in this version.", "このバージョンでは、マウント、消去、パーティション編集は利用できません。"),
                )
                .color(theme.colors.text_secondary),
            );
        ContentArea::pane(stack)
    }
}
impl View for Detail {
    fn measure(&self, c: Constraints, ctx: &mut MeasureContext<'_>) -> Size {
        self.content(ctx.theme).measure(c, ctx)
    }
    fn paint(&self, b: Rect, c: &mut PaintContext<'_>) {
        self.content(c.theme).paint(b, c);
    }
    fn handle_event(&self, b: Rect, e: &ViewEvent, c: &mut EventContext<'_>) -> EventResult {
        self.content(c.theme()).handle_event(b, e, c)
    }
}
struct PartitionMap {
    core: Rc<Core>,
    disk: Id,
}
impl View for PartitionMap {
    fn measure(&self, c: Constraints, _: &mut MeasureContext<'_>) -> Size {
        c.constrain(Size::new(c.maximum.width, ui_size::BAR_ROW))
    }
    fn paint(&self, b: Rect, c: &mut PaintContext<'_>) {
        let m = self.core.model.borrow();
        let Some(disk) = m.node(self.disk).filter(|d| d.bytes > 0) else {
            return;
        };
        let mut x = b.origin.x;
        for part in m.children(disk.id) {
            let width = b.size.width * (part.bytes as f64 / disk.bytes as f64) as f32;
            let color = if part.kind == Kind::Unallocated {
                c.theme.colors.surface_subtle
            } else if part.read_only == Some(true) {
                c.theme.colors.text_secondary
            } else {
                c.theme.colors.accent
            };
            fill(rect(x, b.origin.y + UiSpacing::DEFAULT.small, width, ui_size::BAR_HEIGHT), color, c);
            if x > b.origin.x && width > 1.0 {
                fill(
                    rect(x, b.origin.y + UiSpacing::DEFAULT.small, 1.0, ui_size::BAR_HEIGHT),
                    c.theme.colors.background,
                    c,
                );
            }
            x += width;
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use appcore::viewkit::draw_command::DisplayList;
    use appcore::viewkit::typography::TextMeasurer;
    fn paint(
        view: &DiskView,
        width: f32,
        theme: &Theme,
    ) -> (
        DisplayList,
        Vec<appcore::viewkit::accessibility::AccessibilityNode>,
    ) {
        let mut list = DisplayList::new();
        let mut nodes = Vec::new();
        let mut text = TextMeasurer::new();
        let bounds = rect(0.0, 0.0, width, 640.0);
        view.paint(
            bounds,
            &mut PaintContext::new(&mut list, theme, &theme.typography, &mut text)
                .with_viewport_bounds(bounds)
                .with_accessibility_nodes(&mut nodes),
        );
        (list, nodes)
    }
    #[test]
    fn localized_disk_inspection_keeps_device_names_and_action_availability() {
        use appcore::viewkit::draw_command::DrawCommand;
        for (language, title, refresh, erase, layout) in [
            (Language::English, "Disk Utility", "Refresh", "Erase", "Partition layout"),
            (Language::Japanese, "ディスクユーティリティ", "再読み込み", "消去", "パーティション構成"),
        ] {
            let view = DiskView::with_model(Model::sample(), language);
            assert_eq!(view.window_title(), title);
            assert!(view.core.model.borrow_mut().select(1));
            for theme in [&Theme::LIGHT, &Theme::DARK] {
                for width in [480.0, 960.0] {
                    let (list, nodes) = paint(&view, width, theme);
                    for label in ["Preview SSD", layout] {
                        assert!(list.commands().iter().any(|draw| matches!(draw,
                            DrawCommand::DrawText { command } if command.text == label
                        )), "{language:?} {width}: missing label {label}");
                    }
                    assert!(nodes.iter().any(|node| node.label.as_deref() == Some(refresh) && node.enabled));
                    if width >= theme.layout.content_max_width {
                        assert!(nodes.iter().any(|node| node.label.as_deref() == Some(erase) && !node.enabled));
                    }
                }
            }
            assert_eq!(view.core.model.borrow().selected, Some(1));
        }
    }

    #[test]
    fn native_toolbar_and_panes_stay_reachable_in_both_layouts_and_themes() {
        use appcore::viewkit::draw_command::DrawCommand;
        let view = DiskView::with_model(Model::sample(), Language::English);
        for theme in [Theme::LIGHT, Theme::DARK] {
            for width in [320.0, 699.0, 700.0, 960.0, 1600.0] {
                for open in [false, true] {
                    view.core.model.borrow_mut().detail_open = open;
                    let (list, nodes) = paint(&view, width, &theme);
                    let toolbar = nodes
                        .iter()
                        .find(|n| n.role == AccessibilityRole::Toolbar)
                        .unwrap()
                        .bounds;
                    assert_eq!(toolbar.origin.y, 0.0);
                    assert!(
                        nodes
                            .iter()
                            .any(|n| n.label.as_deref() == Some("Refresh") && n.enabled)
                    );
                    assert_eq!(
                        nodes.iter().any(|n| n.label.as_deref() == Some("Disks")),
                        width < theme.layout.content_max_width && open
                    );
                    for node in nodes.iter().filter(|n| n.role == AccessibilityRole::Button) {
                        assert!(node.bounds.origin.x >= 0.0);
                        assert!(node.bounds.origin.x + node.bounds.size.width <= width + 0.01);
                        if node.bounds.origin.y < toolbar.size.height {
                            assert!(
                                node.bounds.origin.y + node.bounds.size.height
                                    <= toolbar.size.height
                            );
                        }
                    }
                    if width >= theme.layout.content_max_width {
                        assert!(list.commands().iter().any(|cmd| matches!(cmd,
                            DrawCommand::PushRoundedCornersClip { rect, radii }
                                if rect.origin.x > 0.0 && rect.origin.y == toolbar.size.height
                                    && radii[0] == theme.radius.extra_large
                        )));
                    }
                }
            }
        }
    }
    #[test]
    fn compact_back_button_preserves_the_selected_volume() {
        use appcore::viewkit::platform::PointerButton;
        let view = DiskView::with_model(Model::sample(), Language::English);
        view.core.model.borrow_mut().select(41);
        let b = rect(0.0, 0.0, 360.0, 480.0);
        let theme = Theme::LIGHT;
        let (_, nodes) = paint(&view, 360.0, &theme);
        let back = nodes
            .iter()
            .find(|n| n.label.as_deref() == Some("Disks"))
            .unwrap()
            .bounds;
        let position = Point::new(
            back.origin.x + back.size.width / 2.0,
            back.origin.y + back.size.height / 2.0,
        );
        let mut measurer = TextMeasurer::new();
        let mut c = EventContext::new(&theme, &theme.typography, &mut measurer);
        for e in [
            ViewEvent::PointerPressed {
                position,
                button: PointerButton::Primary,
            },
            ViewEvent::PointerReleased {
                position,
                button: PointerButton::Primary,
            },
        ] {
            view.handle_event(b, &e, &mut c);
        }
        assert!(!view.core.model.borrow().detail_open);
        assert_eq!(view.core.model.borrow().selected, Some(41));
        assert!(
            view.core
                .model
                .borrow()
                .visible()
                .iter()
                .any(|(id, _)| *id == 41)
        );
    }
    #[test]
    fn unconnected_backend_is_empty_and_never_becomes_a_sample_on_refresh() {
        let mut m = Model::sample();
        m.nodes.clear();
        m.selected = None;
        m.preview = false;
        m.refresh();
        assert!(m.nodes.is_empty());
        let view = DiskView::with_model(m, Language::English);
        let mut list = DisplayList::new();
        let theme = Theme::DARK;
        let mut measurer = TextMeasurer::new();
        view.paint(
            rect(0.0, 0.0, 320.0, 480.0),
            &mut PaintContext::new(&mut list, &theme, &theme.typography, &mut measurer),
        );
        assert!(!list.commands().is_empty());
    }
    #[test]
    fn preview_paints_all_node_kinds_at_both_widths() {
        let view = DiskView::with_model(Model::sample(), Language::English);
        let theme = Theme::LIGHT;
        for width in [320.0, 960.0] {
            for id in [1, 10, 11, 41, 50, 111] {
                view.core.model.borrow_mut().select(id);
                let mut list = DisplayList::new();
                let mut measurer = TextMeasurer::new();
                view.paint(
                    rect(0.0, 0.0, width, 480.0),
                    &mut PaintContext::new(&mut list, &theme, &theme.typography, &mut measurer),
                );
                assert!(!list.commands().is_empty());
            }
        }
    }

    #[test]
    fn native_sidebar_selection_survives_reconstruction_between_press_and_release() {
        use appcore::viewkit::platform::PointerButton;
        let view = DiskView::with_model(Model::sample(), Language::English);
        let theme = Theme::LIGHT;
        view.core.model.borrow_mut().toggle(40);
        let name = view.core.model.borrow().node(41).unwrap().name.clone();
        let (_, nodes) = paint(&view, 960.0, &theme);
        let row = nodes
            .iter()
            .filter(|n| {
                n.label.as_deref() == Some(name.as_str()) && n.role == AccessibilityRole::Button
            })
            .max_by(|a, b| a.bounds.origin.x.total_cmp(&b.bounds.origin.x))
            .unwrap()
            .bounds;
        let position = Point::new(
            row.origin.x + row.size.width / 2.0,
            row.origin.y + row.size.height / 2.0,
        );
        let mut text = TextMeasurer::new();
        let mut context = EventContext::new(&theme, &theme.typography, &mut text);
        for event in [
            ViewEvent::PointerPressed {
                position,
                button: PointerButton::Primary,
            },
            ViewEvent::PointerReleased {
                position,
                button: PointerButton::Primary,
            },
        ] {
            view.clone()
                .handle_event(rect(0.0, 0.0, 960.0, 640.0), &event, &mut context);
        }
        assert_eq!(view.core.model.borrow().selected, Some(41));
        let (_, nodes) = paint(&view, 960.0, &theme);
        assert!(
            nodes
                .iter()
                .any(|n| n.label.as_deref() == Some("Storage usage")
                    && n.role == AccessibilityRole::ProgressIndicator)
        );
    }

    #[test]
    fn incomplete_disk_does_not_claim_a_complete_map() {
        use appcore::viewkit::draw_command::DrawCommand;
        for size in [0, 2 * 1024 * 1024 * 1024] {
            let mut model = Model::sample();
            model.preview = false;
            model.partial = true;
            let disk = model.nodes.iter_mut().find(|n| n.kind == Kind::Disk).unwrap();
            disk.bytes = size;
            let id = disk.id;
            assert!(model.select(id));
            let view = DiskView::with_model(model, Language::English);
            for theme in [&Theme::LIGHT, &Theme::DARK] {
                for width in [480.0, 960.0] {
                    let (list, _) = paint(&view, width, theme);
                    let has = |text: &str| list.commands().iter().any(|draw| matches!(draw,
                        DrawCommand::DrawText { command } if command.text.contains(text)
                    ));
                    assert_eq!(has("Capacity unknown"), size == 0);
                    assert!(has("Only confirmed"));
                    assert!(!has("Partition layout"));
                }
            }
        }
    }

    #[test]
    fn read_only_reason_follows_volume_and_refresh_state() {
        use appcore::viewkit::draw_command::DrawCommand;
        for (language, message) in [
            (Language::English, "Writes may"),
            (Language::Japanese, "書き込みが中断"),
        ] {
            let mut model = Model::sample();
            model.nodes.iter_mut().find(|n| n.id == 41).unwrap().read_only = Some(true);
            let view = DiskView::with_model(model, language);
            view.core.reasons.borrow_mut().insert(41, ReadOnlyReason::Unclean);
            view.core.reasons.borrow_mut().insert(21, ReadOnlyReason::Policy);
            for theme in [&Theme::LIGHT, &Theme::DARK] {
                for width in [480.0, 960.0] {
                    for (id, loading, shown) in [(41, false, true), (21, false, false), (41, true, false)] {
                        assert!(view.core.model.borrow_mut().select(id));
                        view.core.model.borrow_mut().loading = loading;
                        let (list, _) = paint(&view, width, theme);
                        let visible = list.commands().iter().any(|draw| matches!(draw,
                            DrawCommand::DrawText { command } if command.text.contains(message)
                        ));
                        assert_eq!(visible, shown, "{language:?} width={width} id={id} loading={loading}");
                    }
                }
            }
        }
    }

    #[test]
    fn recovery_guidance_precedes_usage_and_never_survives_a_failed_refresh() {
        use appcore::viewkit::draw_command::DrawCommand;
        let mut model = Model::sample();
        model.preview = false;
        model.nodes.iter_mut().find(|n| n.id == 41).unwrap().read_only = Some(true);
        assert!(model.select(41));
        let view = DiskView::with_model(model, Language::English);
        for theme in [&Theme::LIGHT, &Theme::DARK] {
            for width in [480.0, 960.0] {
                let texts = || {
                    let (list, _) = paint(&view, width, theme);
                    list.commands().iter().filter_map(|cmd| match cmd {
                        DrawCommand::DrawText { command } => Some(command.text.to_string()),
                        _ => None,
                    }).collect::<Vec<_>>().join(" ")
                };
                view.core.model.borrow_mut().error = None;
                view.core.reasons.borrow_mut().clear();
                assert!(texts().contains("reason is unavailable"));
                for (reason, phrase) in [
                    (ReadOnlyReason::Errors, "File system errors"),
                    (ReadOnlyReason::SyncUnavailable, "Storage I/O failure"),
                    (ReadOnlyReason::Recovery, "Recovery pending"),
                    (ReadOnlyReason::Unclean, "Check required"),
                ] {
                    view.core.reasons.borrow_mut().insert(41, reason);
                    let content = texts();
                    assert!(content.find(phrase).unwrap() < content.find("Storage usage").unwrap());
                }
                view.core.model.borrow_mut().error = Some(InventoryIssue::RefreshFailed);
                for id in [1, 40, 41] {
                    assert!(view.core.model.borrow_mut().select(id));
                    let stale = texts();
                    assert!(stale.contains("Access could not be checked"));
                    assert!(!stale.contains("Check required") && !stale.contains("Read/write"));
                }
            }
        }
    }

    #[test]
    fn storage_mutations_remain_disabled_and_refresh_does_not_reenable_them() {
        let view = DiskView::with_model(Model::sample(), Language::English);
        for selected in [1, 41] {
            view.core.model.borrow_mut().select(selected);
            for refresh in [false, true] {
                if refresh {
                    view.core.pending.set(Some(Action::Refresh));
                    view.core.apply();
                }
                let (_, nodes) = paint(&view, 960.0, &Theme::LIGHT);
                let mutations: Vec<_> = nodes
                    .iter()
                    .filter(|n| {
                        n.label.as_deref().is_some_and(|label| {
                            matches!(label, "Mount" | "Unmount" | "Partition" | "Erase")
                        })
                    })
                    .collect();
                assert_eq!(mutations.len(), 3);
                assert!(mutations.iter().all(|n| !n.enabled));
            }
        }
    }
}
