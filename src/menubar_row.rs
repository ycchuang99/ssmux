use crate::menubar_style::{rgb, surface, symbol, AMBER, MINT, MUTED};
use std::cell::{Cell, RefCell};

use crate::{
    config::ConnectionConfig,
    menubar_popover::{ROW_HEIGHT, WIDTH},
    session::{ConnectionState, FailureKind},
};
use anyhow::{Context, Result};
use objc2::{
    define_class, msg_send, rc::Retained, sel, DefinedClass, MainThreadMarker, MainThreadOnly,
};
use objc2_app_kit::{
    NSAccessibility, NSBezelStyle, NSBox, NSBoxType, NSButton, NSCellImagePosition, NSColor,
    NSControlSize, NSFont, NSImage, NSImageSymbolConfiguration, NSProgressIndicator,
    NSProgressIndicatorStyle, NSSwitch, NSTextAlignment, NSTextField, NSView, NSWorkspace,
};
use objc2_foundation::{NSObject, NSObjectProtocol, NSPoint, NSRect, NSSize, NSString};
use tao::event_loop::EventLoopProxy;
use tray_icon::menu::{MenuEvent, MenuId, Submenu};

pub struct RowState {
    view: Retained<NSView>,
    header: Retained<NSView>,
    details: Retained<NSView>,
    metadata: Retained<NSView>,
    info: Retained<NSButton>,
    show_metadata: Cell<bool>,
    disclosure: Retained<NSButton>,
    expanded: Cell<bool>,
    button: Retained<NSSwitch>,
    tile: Retained<NSBox>,
    alert: Retained<NSBox>,
    retry: Retained<NSButton>,
    action: MenuId,
    actions: Submenu,
    recovery_action: MenuId,
    copy_action: MenuId,
    layout_action: MenuId,
    recovery: Retained<NSButton>,
    status: Retained<NSTextField>,
    state_label: Retained<NSTextField>,
    dot: Retained<NSTextField>,
    spinner: Retained<NSProgressIndicator>,
    last_status: RefCell<Option<LastStatus>>,
    hint: Retained<NSTextField>,
    proxy: EventLoopProxy<MenuEvent>,
    name: String,
    interactive: bool,
}

struct LastStatus {
    state: ConnectionState,
    error: Option<String>,
    failure: Option<FailureKind>,
    retry_attempt: u8,
    reduce_motion: bool,
}

define_class!(
    #[unsafe(super = NSObject)]
    #[thread_kind = MainThreadOnly]
    #[ivars = RowState]
    pub struct ConnectionRow;
    unsafe impl NSObjectProtocol for ConnectionRow {}
    impl ConnectionRow {
        #[unsafe(method(recoverSession:))]
        fn recover_session(&self, _sender: &NSButton) {
            self.send(self.ivars().recovery_action.clone());
        }
        #[unsafe(method(toggleSession:))]
        fn toggle_session(&self, _sender: &objc2_app_kit::NSControl) {
            self.send(self.ivars().action.clone());
        }
        #[unsafe(method(copyAddress:))]
        fn copy_address(&self, _sender: &NSButton) {
            self.send(self.ivars().copy_action.clone());
        }
        #[unsafe(method(showActions:))]
        fn show_actions(&self, sender: &NSButton) {
            crate::menubar_popover::show_action_menu(&self.ivars().actions, sender);
        }
        #[unsafe(method(toggleMetadata:))]
        fn toggle_metadata(&self, _: &NSButton){
            let row=self.ivars();
            row.show_metadata.set(!row.show_metadata.get());
            self.layout();
        }
        #[unsafe(method(toggleDetails:))]
        fn toggle_details(&self, _sender: &NSButton) {
            let row = self.ivars();
            row.expanded.set(!row.expanded.get());
            row.show_metadata.set(false);
            self.update_disclosure();
            self.layout();
        }
    }
);

impl ConnectionRow {
    pub fn new(
        connection: &ConnectionConfig,
        actions: &Submenu,
        action: MenuId,
        recovery_action: MenuId,
        copy_action: MenuId,
        layout_action: MenuId,
        proxy: EventLoopProxy<MenuEvent>,
    ) -> Result<Retained<Self>> {
        let mtm = MainThreadMarker::new().context("menu rows require the main thread")?;
        let view = NSView::initWithFrame(NSView::alloc(mtm), rect(0., 0., WIDTH, ROW_HEIGHT));
        let header = NSView::initWithFrame(NSView::alloc(mtm), rect(0., 0., WIDTH, ROW_HEIGHT));
        view.addSubview(&header);
        let title = if connection.pinned {
            format!("★ {}", connection.name)
        } else {
            connection.name.clone()
        };
        let tile = surface(&header, 0x213149, 10.);
        tile.setFrame(rect(17., 17., 34., 34.));
        let name = label(&title, rect(61., 35., WIDTH - 204., 20.), mtm);
        name.setFont(Some(&NSFont::boldSystemFontOfSize(13.)));
        name.sizeToFit();
        name.setFrame(rect(
            61.,
            35.,
            name.frame().size.width.min(WIDTH - 210.),
            20.,
        ));
        name.setToolTip(Some(&NSString::from_str(&connection.name)));
        header.addSubview(&name);
        let address = crate::menubar::local_address(connection);
        let route = label(
            address.as_deref().unwrap_or("No local address"),
            rect(61., 13., 170., 20.),
            mtm,
        );
        route.setFont(Some(&NSFont::monospacedSystemFontOfSize_weight(12., 0.)));
        route.setTextColor(Some(&NSColor::secondaryLabelColor()));
        route.sizeToFit();
        route.setFrame(rect(61., 13., route.frame().size.width.min(134.), 18.));
        header.addSubview(&route);
        let copy = icon_button("doc.on.doc", "Copy Local Address", mtm);
        copy.setFrame(rect(WIDTH - 124., 19., 28., 30.));
        copy.setHidden(address.is_none());
        copy.setAccessibilityLabel(Some(&NSString::from_str(&format!(
            "Copy local address for {}",
            connection.name
        ))));
        header.addSubview(&copy);
        let state_x = route.frame().origin.x + route.frame().size.width + 10.;
        let state_label = label("", rect(state_x, 13., WIDTH - 128. - state_x, 18.), mtm);
        state_label.setFont(Some(&NSFont::systemFontOfSize(12.)));
        header.addSubview(&state_label);
        let dot = label("○", rect(17., 22., 34., 24.), mtm);
        dot.setAlignment(NSTextAlignment::Center);
        dot.setFont(Some(&NSFont::boldSystemFontOfSize(17.)));
        header.addSubview(&dot);
        let spinner = NSProgressIndicator::new(mtm);
        spinner.setStyle(NSProgressIndicatorStyle::Spinning);
        spinner.setControlSize(NSControlSize::Small);
        spinner.setIndeterminate(true);
        spinner.setDisplayedWhenStopped(false);
        spinner.setFrame(rect(26., 26., 16., 16.));
        spinner.setHidden(true);
        header.addSubview(&spinner);
        let alert = surface(&view, 0x392c2b, 11.);
        let retry = NSButton::new(mtm);
        retry.setTitle(&NSString::from_str("Retry"));
        retry.setControlSize(NSControlSize::Small);
        retry.setBezelStyle(NSBezelStyle::Push);
        retry.setContentTintColor(Some(&rgb(AMBER)));
        retry.setAccessibilityLabel(Some(&NSString::from_str(&format!(
            "Retry {}",
            connection.name
        ))));
        view.addSubview(&retry);
        let status = NSTextField::wrappingLabelWithString(&NSString::from_str(""), mtm);
        status.setFont(Some(&NSFont::boldSystemFontOfSize(12.)));
        status.setTextColor(Some(&rgb(AMBER)));
        status.setHidden(true);
        view.addSubview(&status);
        let hint = NSTextField::wrappingLabelWithString(&NSString::from_str(""), mtm);
        hint.setFont(Some(&NSFont::systemFontOfSize(12.)));
        hint.setTextColor(Some(&rgb(0xe5ccbb)));
        view.addSubview(&hint);
        let recovery = NSButton::new(mtm);
        recovery.setBezelStyle(NSBezelStyle::Push);
        recovery.setControlSize(NSControlSize::Small);
        recovery.setFont(Some(&NSFont::systemFontOfSize(12.)));
        recovery.setHidden(true);
        view.addSubview(&recovery);
        let button = NSSwitch::new(mtm);
        button.setControlSize(NSControlSize::Small);
        button.setFrame(rect(WIDTH - 92., 20., 42., 28.));
        header.addSubview(&button);
        let disclosure = icon_button("chevron.right", "Show Session Details", mtm);
        disclosure.setFrame(rect(63. + name.frame().size.width, 31., 22., 26.));
        header.addSubview(&disclosure);
        let hit = NSButton::new(mtm);
        hit.setFrame(rect(12., 4., disclosure.frame().origin.x - 12., 60.));
        hit.setTitle(&NSString::from_str(""));
        hit.setBordered(false);
        hit.setTransparent(true);
        hit.setAccessibilityElement(false);
        hit.setToolTip(Some(&NSString::from_str(&format!(
            "{}  ·  {}",
            connection.name,
            target_caption(&connection.target)
        ))));
        header.addSubview(&hit);
        let more = icon_button("ellipsis", "Session Actions", mtm);
        more.setFrame(rect(WIDTH - 47., 19., 30., 30.));
        more.setAccessibilityLabel(Some(&NSString::from_str(&format!(
            "Actions for {}",
            connection.name
        ))));
        more.setToolTip(Some(&NSString::from_str("Session Actions")));
        header.addSubview(&more);
        let metadata = session_metadata(connection, mtm);
        view.addSubview(&metadata);
        let details = route_card(connection, mtm);
        let info = icon_button("info.circle", "Full connection details", mtm);
        info.setFrame(rect(WIDTH - 62., 62., 26., 26.));
        info.setAccessibilityLabel(Some(&NSString::from_str(&format!(
            "Full connection details for {}",
            connection.name
        ))));
        details.addSubview(&info);
        view.addSubview(&details);
        let separator = NSBox::new(mtm);
        separator.setBoxType(NSBoxType::Separator);
        separator.setFrame(rect(16., 0., WIDTH - 32., 1.));
        view.addSubview(&separator);
        let row = Self::alloc(mtm).set_ivars(RowState {
            view,
            header,
            details,
            metadata,
            info,
            show_metadata: Cell::new(false),
            disclosure,
            expanded: Cell::new(false),
            button,
            tile,
            alert,
            retry,
            action,
            actions: actions.clone(),
            recovery_action,
            copy_action,
            layout_action,
            recovery,
            status,
            state_label,
            dot,
            spinner,
            last_status: RefCell::new(None),
            hint,
            proxy,
            name: connection.name.clone(),
            interactive: crate::ssm::is_interactive(connection),
        });
        let row: Retained<Self> = unsafe { msg_send![super(row), init] };
        unsafe {
            row.ivars().info.setTarget(Some(&row));
            row.ivars().info.setAction(Some(sel!(toggleMetadata:)));
            hit.setTarget(Some(&row));
            hit.setAction(Some(sel!(toggleDetails:)));
            row.ivars().retry.setTarget(Some(&row));
            row.ivars().retry.setAction(Some(sel!(toggleSession:)));
            row.ivars().recovery.setTarget(Some(&row));
            row.ivars().recovery.setAction(Some(sel!(recoverSession:)));
            row.ivars().button.setTarget(Some(&row));
            row.ivars().button.setAction(Some(sel!(toggleSession:)));
            row.ivars().disclosure.setTarget(Some(&row));
            row.ivars().disclosure.setAction(Some(sel!(toggleDetails:)));
            copy.setTarget(Some(&row));
            copy.setAction(Some(sel!(copyAddress:)));
            more.setTarget(Some(&row));
            more.setAction(Some(sel!(showActions:)));
        }
        row.update_disclosure();
        row.update(ConnectionState::Stopped, None, None, 0);
        Ok(row)
    }

    fn send(&self, id: MenuId) {
        let _ = self.ivars().proxy.send_event(MenuEvent { id });
    }

    pub fn view(&self) -> &NSView {
        &self.ivars().view
    }

    fn layout(&self) {
        let row = self.ivars();
        let expanded = row.expanded.get();
        let show_metadata = expanded && row.show_metadata.get();
        row.metadata.setHidden(!show_metadata);
        row.info.setAccessibilityExpanded(show_metadata);
        let metadata_height = if show_metadata {
            row.metadata.frame().size.height
        } else {
            0.
        };
        row.details
            .setFrameOrigin(NSPoint::new(16., metadata_height));
        let details_height = if expanded {
            row.details.frame().size.height + metadata_height
        } else {
            0.
        };
        row.details.setHidden(!expanded);
        let problem = !row.status.isHidden();
        let has_hint = !row.hint.stringValue().is_empty();
        let hint_width = WIDTH - if problem { 168. } else { 60. };
        let status_height = if problem {
            text_height(&row.status, hint_width) + 3.
        } else {
            0.
        };
        let hint_height = if has_hint {
            text_height(&row.hint, hint_width)
        } else {
            0.
        };
        let message_height = if has_hint || problem {
            (status_height + hint_height).max(if problem { 52. } else { 18. }) + 30.
        } else {
            0.
        };
        row.alert.setHidden(message_height == 0.);
        row.alert.setFrame(rect(
            17.,
            details_height + 9.,
            WIDTH - 34.,
            (message_height - 9.).max(0.),
        ));
        row.status.setFrame(rect(
            29.,
            details_height + message_height - 10. - status_height,
            hint_width,
            status_height,
        ));
        row.hint.setFrame(rect(
            29.,
            details_height + message_height - 10. - status_height - hint_height,
            hint_width,
            hint_height,
        ));
        row.hint.setHidden(!has_hint);
        row.recovery
            .setFrame(rect(WIDTH - 125., details_height + 16., 96., 24.));
        row.retry
            .setFrame(rect(WIDTH - 125., details_height + 43., 96., 24.));
        let height = ROW_HEIGHT + message_height + details_height;
        row.header
            .setFrame(rect(0., height - ROW_HEIGHT, WIDTH, ROW_HEIGHT));
        let mut frame = row.view.frame();
        let changed = frame.size.height != height;
        frame.size.height = height;
        row.view.setFrame(frame);
        if changed {
            self.send(row.layout_action.clone());
        }
    }

    fn update_disclosure(&self) {
        let row = self.ivars();
        let expanded = row.expanded.get();
        let description = format!(
            "{} details for {}",
            if expanded { "Hide" } else { "Show" },
            row.name
        );
        row.disclosure
            .setAccessibilityLabel(Some(&NSString::from_str(&description)));
        row.disclosure.setAccessibilityExpanded(expanded);
        row.disclosure
            .setToolTip(Some(&NSString::from_str(&description)));
        set_symbol(
            &row.disclosure,
            if expanded {
                "chevron.down"
            } else {
                "chevron.right"
            },
            &description,
        );
    }

    pub fn update(
        &self,
        state: ConnectionState,
        error: Option<&str>,
        failure: Option<FailureKind>,
        retry_attempt: u8,
    ) {
        let row = self.ivars();
        // AppKit toggles the switch before dispatching its action. A failed retry
        // can return to the same error without changing the cached row status.
        let desired = isize::from(state.is_active() && state != ConnectionState::Stopping);
        if row.button.state() != desired {
            row.button.setState(desired);
        }
        let reduce_motion = NSWorkspace::sharedWorkspace().accessibilityDisplayShouldReduceMotion();
        if row.last_status.borrow().as_ref().is_some_and(|last| {
            last.state == state
                && last.error.as_deref() == error
                && last.failure == failure
                && last.retry_attempt == retry_attempt
                && last.reduce_motion == reduce_motion
        }) {
            return;
        }
        *row.last_status.borrow_mut() = Some(LastStatus {
            state,
            error: error.map(str::to_owned),
            failure,
            retry_attempt,
            reduce_motion,
        });
        let (action, status, color) = match state {
            ConnectionState::Running => ("Disconnect", "Tunnel Ready", rgb(MINT)),
            ConnectionState::Connecting => ("Cancel", "Connecting…", rgb(AMBER)),
            ConnectionState::Reconnecting => ("Cancel", "Retry pending", rgb(AMBER)),
            ConnectionState::Disconnected => ("Reconnect", "Interrupted", rgb(AMBER)),
            ConnectionState::Stopping => ("Disconnect", "Disconnecting…", rgb(AMBER)),
            ConnectionState::Stopped => ("Connect", "Off", rgb(MUTED)),
            ConnectionState::Failed => ("Reconnect", "Failed", rgb(AMBER)),
        };
        let problem = matches!(
            state,
            ConnectionState::Failed | ConnectionState::Disconnected
        );
        let status_text = if problem {
            failure.map(|kind| kind.summary()).unwrap_or(status)
        } else {
            status
        };
        row.status.setStringValue(&NSString::from_str(status_text));
        row.status.setHidden(!problem);
        row.status
            .setToolTip(Some(&NSString::from_str(error.unwrap_or(status_text))));
        let status_description = if state == ConnectionState::Running {
            "Tunnel Ready. Remote service availability is not verified."
        } else {
            status_text
        };
        row.state_label.setTextColor(Some(&color));
        row.tile.setFillColor(&rgb(if problem {
            0x432f2d
        } else if state == ConnectionState::Running {
            0x183b40
        } else {
            0x213149
        }));
        row.retry.setHidden(!problem || row.interactive);
        row.state_label.setStringValue(&NSString::from_str(status));
        row.state_label
            .setToolTip(Some(&NSString::from_str(status_description)));
        row.dot.setStringValue(&NSString::from_str(match state {
            ConnectionState::Running => "✓",
            ConnectionState::Stopped => "○",
            ConnectionState::Connecting
            | ConnectionState::Reconnecting
            | ConnectionState::Stopping => "⌛︎",
            _ => "!",
        }));
        row.dot.setTextColor(Some(&color));
        row.dot
            .setAccessibilityLabel(Some(&NSString::from_str(status_description)));
        row.dot
            .setToolTip(Some(&NSString::from_str(status_description)));
        let pending = matches!(
            state,
            ConnectionState::Connecting | ConnectionState::Reconnecting | ConnectionState::Stopping
        );
        let animate = pending && !reduce_motion;
        row.dot.setHidden(animate);
        row.spinner
            .setAccessibilityLabel(Some(&NSString::from_str(status_text)));
        row.spinner
            .setToolTip(Some(&NSString::from_str(status_text)));
        if animate && row.spinner.isHidden() {
            row.spinner.setHidden(false);
            unsafe {
                row.spinner.startAnimation(None);
            }
        } else if !animate && !row.spinner.isHidden() {
            unsafe {
                row.spinner.stopAnimation(None);
            }
            row.spinner.setHidden(true);
        }
        let hint = status_hint(state, failure, retry_attempt, row.interactive);
        row.hint.setStringValue(&NSString::from_str(&hint));
        row.hint.setToolTip(Some(&NSString::from_str(&hint)));
        let recovery_title = match failure {
            Some(FailureKind::SsoExpired) => "Sign In…",
            Some(FailureKind::PortInUse) => "Change Port…",
            Some(FailureKind::MissingDependency) => "Check Setup",
            _ => "Details…",
        };
        row.recovery.setTitle(&NSString::from_str(recovery_title));
        row.recovery.setHidden(!problem);
        row.recovery
            .setAccessibilityLabel(Some(&NSString::from_str(&format!(
                "{recovery_title} {}",
                row.name
            ))));
        let description = if row.interactive {
            "Edit to choose a forwarding document"
        } else {
            action
        };
        row.button
            .setEnabled(!row.interactive && state != ConnectionState::Stopping);
        row.button
            .setAccessibilityLabel(Some(&NSString::from_str(&format!(
                "{description} {}. {status}",
                row.name
            ))));
        row.button.setToolTip(Some(&NSString::from_str(&format!(
            "{status_description} — {description}"
        ))));
        self.layout();
    }
}

fn status_hint(
    state: ConnectionState,
    failure: Option<FailureKind>,
    retry_attempt: u8,
    interactive: bool,
) -> String {
    if interactive {
        "Choose a port-forwarding document in Edit Session.".to_owned()
    } else if matches!(
        state,
        ConnectionState::Failed | ConnectionState::Disconnected
    ) {
        failure
            .map(|kind| kind.suggestion().to_owned())
            .unwrap_or_else(|| "Open Details for the diagnostic output.".to_owned())
    } else if state == ConnectionState::Reconnecting {
        format!("Retry {retry_attempt} of 3 · Switch off to cancel.")
    } else {
        String::new()
    }
}

fn target_caption(target: &str) -> String {
    match target.strip_prefix("asg:") {
        Some(group) => format!("ASG · {group}"),
        None => format!("Target · {target}"),
    }
}

fn destination(connection: &ConnectionConfig) -> String {
    let host = connection
        .parameters
        .get("host")
        .unwrap_or(&connection.target);
    match connection.parameters.get("portNumber") {
        Some(port) => format!("{host}:{port}"),
        None => host.clone(),
    }
}

fn route_nodes(c: &ConnectionConfig) -> [(&'static str, &'static str, String); 3] {
    let (kind, hop) = match c.target.strip_prefix("asg:") {
        Some(group) => ("Auto Scaling group", group),
        None => ("SSM target", c.target.as_str()),
    };
    let remote = c
        .parameters
        .get("host")
        .and_then(|s| s.split_once('.'))
        .filter(|(_, domain)| domain.ends_with(".rds.amazonaws.com"));
    let (label, value) = match remote {
        Some((db, _)) => (
            "RDS",
            match c.parameters.get("portNumber") {
                Some(port) => format!("{db}:{port}"),
                None => db.to_string(),
            },
        ),
        None => ("Destination", destination(c)),
    };
    [
        (
            "desktopcomputer",
            "Local",
            crate::menubar::local_address(c).unwrap_or_else(|| "No local port".into()),
        ),
        ("server.rack", kind, hop.to_owned()),
        ("cylinder", label, value),
    ]
}

fn route_card(connection: &ConnectionConfig, mtm: MainThreadMarker) -> Retained<NSView> {
    let height = 96.;
    let width = WIDTH - 56.;
    let details = NSView::initWithFrame(NSView::alloc(mtm), rect(16., 0., WIDTH - 32., height));
    let background = surface(&details, 0x192a40, 13.);
    background.setFrame(rect(0., 8., WIDTH - 32., height - 8.));
    let hop_width = width / 3.;
    for (i, (icon, title, value)) in route_nodes(connection).into_iter().enumerate() {
        let x = 12. + i as f64 * hop_width;
        let center = x + hop_width / 2.;
        let circle = surface(&details, 0x1c4348, 15.);
        circle.setFrame(rect(center - 15., height - 40., 30., 30.));
        symbol(&details, icon, rect(center - 9., height - 34., 18., 18.));
        if i < 2 {
            symbol(
                &details,
                "arrow.right",
                rect(x + hop_width - 9., height - 34., 18., 18.),
            );
        }
        let caption = label(title, rect(x, height - 60., hop_width, 16.), mtm);
        caption.setFont(Some(&NSFont::systemFontOfSize(11.)));
        caption.setTextColor(Some(&rgb(MUTED)));
        caption.setAlignment(NSTextAlignment::Center);
        details.addSubview(&caption);
        let field = label(&value, rect(x + 1., height - 77., hop_width - 2., 17.), mtm);
        field.setFont(Some(&NSFont::boldSystemFontOfSize(11.)));
        field.setToolTip(Some(&NSString::from_str(&value)));
        field.setAlignment(NSTextAlignment::Center);
        details.addSubview(&field);
    }
    details
}

fn session_metadata(connection: &ConnectionConfig, mtm: MainThreadMarker) -> Retained<NSView> {
    let width = WIDTH - 56.;
    let destination = detail_field("Destination", &destination(connection), width, mtm);
    let target = detail_field("SSM Target", &connection.target, width, mtm);
    let profile = detail_field(
        "Profile",
        connection.profile.as_deref().unwrap_or("AWS default"),
        (width - 16.) / 2.,
        mtm,
    );
    let region = detail_field(
        "Region",
        connection.region.as_deref().unwrap_or("AWS default"),
        (width - 16.) / 2.,
        mtm,
    );
    let metadata_height = profile.frame().size.height.max(region.frame().size.height);
    let height =
        destination.frame().size.height + target.frame().size.height + metadata_height + 48.;
    let details = NSView::initWithFrame(NSView::alloc(mtm), rect(16., 0., WIDTH - 32., height));
    let background = surface(&details, 0x192a40, 13.);
    background.setFrame(rect(0., 8., WIDTH - 32., height - 8.));
    let mut y = height - 12.;
    for field in [&destination, &target] {
        y -= field.frame().size.height;
        field.setFrameOrigin(NSPoint::new(12., y));
        details.addSubview(field);
        y -= 8.;
    }
    for (field, x) in [(&profile, 12.), (&region, 20. + width / 2.)] {
        field.setFrameOrigin(NSPoint::new(x, y - field.frame().size.height));
        details.addSubview(field);
    }
    details
}

fn detail_field(title: &str, value: &str, width: f64, mtm: MainThreadMarker) -> Retained<NSView> {
    let value_label = NSTextField::wrappingLabelWithString(&NSString::from_str(value), mtm);
    value_label.setFont(Some(&NSFont::monospacedSystemFontOfSize_weight(12., 0.)));
    value_label.setSelectable(true);
    value_label.setToolTip(Some(&NSString::from_str(value)));
    let value_height = text_height(&value_label, width);
    value_label.setFrame(rect(0., 0., width, value_height));
    let title_label = label(title, rect(0., value_height + 2., width, 16.), mtm);
    title_label.setFont(Some(&NSFont::systemFontOfSize(12.)));
    title_label.setTextColor(Some(&NSColor::secondaryLabelColor()));
    let field = NSView::initWithFrame(NSView::alloc(mtm), rect(0., 0., width, value_height + 18.));
    field.addSubview(&title_label);
    field.addSubview(&value_label);
    field
}

fn text_height(field: &NSTextField, width: f64) -> f64 {
    field
        .cell()
        .map(|cell| {
            cell.cellSizeForBounds(rect(0., 0., width, 10_000.))
                .height
                .ceil()
        })
        .unwrap_or(18.)
        .max(18.)
}

fn icon_button(symbol: &str, description: &str, mtm: MainThreadMarker) -> Retained<NSButton> {
    let button = NSButton::new(mtm);
    button.setBezelStyle(NSBezelStyle::Push);
    button.setShowsBorderOnlyWhileMouseInside(true);
    button.setControlSize(NSControlSize::Small);
    button.setSymbolConfiguration(Some(
        &NSImageSymbolConfiguration::configurationWithPointSize_weight(11., 0.),
    ));
    button.setTitle(&NSString::from_str(""));
    button.setImagePosition(NSCellImagePosition::ImageOnly);
    button.setAccessibilityLabel(Some(&NSString::from_str(description)));
    button.setToolTip(Some(&NSString::from_str(description)));
    set_symbol(&button, symbol, description);
    button
}

fn set_symbol(button: &NSButton, symbol: &str, description: &str) {
    button.setImage(
        NSImage::imageWithSystemSymbolName_accessibilityDescription(
            &NSString::from_str(symbol),
            Some(&NSString::from_str(description)),
        )
        .as_deref(),
    );
}

fn rect(x: f64, y: f64, w: f64, h: f64) -> NSRect {
    NSRect::new(NSPoint::new(x, y), NSSize::new(w, h))
}

fn label(text: &str, frame: NSRect, mtm: MainThreadMarker) -> Retained<NSTextField> {
    let label = NSTextField::labelWithString(&NSString::from_str(text), mtm);
    label.setFrame(frame);
    label.setFont(Some(&NSFont::systemFontOfSize(13.)));
    label.setTextColor(Some(&NSColor::labelColor()));
    label
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn routine_states_stay_compact_while_failures_and_retries_keep_guidance() {
        for state in [
            ConnectionState::Stopped,
            ConnectionState::Connecting,
            ConnectionState::Running,
            ConnectionState::Stopping,
        ] {
            assert!(status_hint(state, None, 0, false).is_empty());
        }
        assert_eq!(
            status_hint(
                ConnectionState::Failed,
                Some(FailureKind::SsoExpired),
                0,
                false
            ),
            FailureKind::SsoExpired.suggestion()
        );
        assert_eq!(
            status_hint(ConnectionState::Reconnecting, None, 2, false),
            "Retry 2 of 3 · Switch off to cancel."
        );
        assert!(!status_hint(ConnectionState::Stopped, None, 0, true).is_empty());
    }

    #[test]
    fn route_keeps_the_forwarding_group_separate_from_the_database() {
        let connection:ConnectionConfig=toml::from_str("name='prod'\ntarget='asg:example-stage'\n[parameters]\nhost='prod.abc.ap-northeast-1.rds.amazonaws.com'\nlocalPortNumber='13310'\nportNumber='3306'").unwrap();
        let nodes = route_nodes(&connection);
        assert_eq!(nodes[0].2, "localhost:13310");
        assert_eq!(nodes[1].2, "example-stage");
        assert_eq!(nodes[2].2, "prod:3306");
        assert_eq!(
            destination(&connection),
            "prod.abc.ap-northeast-1.rds.amazonaws.com:3306"
        );
    }

    #[test]
    fn custom_routes_do_not_invent_ports_or_database_names() {
        let connection: ConnectionConfig = toml::from_str("name='custom'\ntarget='i-123'").unwrap();
        let nodes = route_nodes(&connection);
        assert_eq!(nodes[0].2, "No local port");
        assert_eq!(nodes[1].2, "i-123");
        assert_eq!(nodes[2].1, "Destination");
    }

    #[test]
    fn target_caption_identifies_the_actual_route() {
        assert_eq!(target_caption("asg:example-stage"), "ASG · example-stage");
        assert_eq!(target_caption("i-123"), "Target · i-123");
    }

    #[test]
    fn expanded_destination_retains_remote_port_and_target_fallback() {
        let mut connection: ConnectionConfig = toml::from_str(
            "name = 'database'\ntarget = 'i-123'\n[parameters]\nportNumber = '5432'\n",
        )
        .unwrap();
        assert_eq!(destination(&connection), "i-123:5432");
        connection
            .parameters
            .insert("host".into(), "db.example.test".into());
        assert_eq!(destination(&connection), "db.example.test:5432");
        connection.parameters.remove("portNumber");
        assert_eq!(destination(&connection), "db.example.test");
    }
}
