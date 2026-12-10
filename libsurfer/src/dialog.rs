use crate::message::Message;
use ecolor::Color32;
use egui::{Layout, RichText};
use emath::Align;

#[derive(Debug, Default, Copy, Clone)]
pub struct ReloadWaveformDialog {
    /// `true` to persist the setting returned by the dialog.
    do_not_show_again: bool,
}

#[derive(Debug, Default, Copy, Clone)]
pub struct OpenSiblingStateFileDialog {
    do_not_show_again: bool,
}

/// The offer to restore an earlier live session (a live Super-VCD run an
/// earlier Surfer had on screen)
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct LiveSessionDialog {
    /// What happened, and what restoring does
    pub text: String,
    /// The control state can be restored (pause again, or run until T
    /// again)
    pub can_control: bool,
    /// The view can be restored (signals, cursor, zoom)
    pub can_view: bool,
    pub do_not_ask_again: bool,
}

/// Draw the dialog offering to restore an earlier live session: both
/// (the default), the control state, the view, or neither.
pub(crate) fn draw_live_session_dialog(
    ctx: &egui::Context,
    dialog: &LiveSessionDialog,
    msgs: &mut Vec<Message>,
) {
    let mut do_not_ask_again = dialog.do_not_ask_again;
    egui::Window::new("Live session")
        .auto_sized()
        .collapsible(false)
        .pivot(egui::Align2::CENTER_CENTER)
        .fixed_pos(ctx.content_rect().center())
        .show(ctx, |ui| {
            ui.set_max_width(560.0);
            ui.label(RichText::new("Restore the live session?").heading());
            ui.add_space(5.0);
            ui.label(&dialog.text);
            ui.add_space(5.0);
            ui.checkbox(&mut do_not_ask_again, "Don't ask again")
                .on_hover_text(
                    "Sets live_session_restore in the config file: \"Always\" (restore all \
                     that applies) if you restore, \"Never\" if not (restore_live_session \
                     still restores on demand)",
                );
            ui.add_space(14.0);
            ui.with_layout(Layout::right_to_left(Align::TOP), |ui| {
                // Sets the style when focused
                ui.style_mut().visuals.widgets.active.weak_bg_fill = Color32::BLUE;
                let close = |control, view| Message::CloseLiveSessionDialog {
                    control,
                    view,
                    do_not_ask_again,
                };
                let mut buttons = vec![];
                if dialog.can_control && dialog.can_view {
                    // (Always restores both: a part is not remembered)
                    let part = |ui: &mut egui::Ui, text| {
                        ui.add_enabled(!do_not_ask_again, egui::Button::new(text))
                            .on_disabled_hover_text(
                                "\"Don't ask again\" remembers Restore both or Neither",
                            )
                    };
                    buttons.push((ui.button("Restore both"), close(true, true)));
                    buttons.push((part(ui, "Control only"), close(true, false)));
                    buttons.push((part(ui, "View only"), close(false, true)));
                } else if dialog.can_control {
                    buttons.push((ui.button("Restore control"), close(true, false)));
                } else {
                    buttons.push((ui.button("Restore view"), close(false, true)));
                }
                buttons.push((ui.button("Neither"), close(false, false)));
                let ids: Vec<_> = buttons.iter().map(|(b, _)| b.id).collect();
                ctx.memory_mut(|mem| {
                    if !matches!(mem.focused(), Some(id) if ids.contains(&id)) {
                        mem.request_focus(ids[0]);
                    }
                });
                if let Some((_, msg)) = buttons.into_iter().find(|(b, _)| b.clicked()) {
                    msgs.push(msg);
                } else if do_not_ask_again != dialog.do_not_ask_again {
                    msgs.push(Message::UpdateLiveSessionDialog(LiveSessionDialog {
                        do_not_ask_again,
                        ..dialog.clone()
                    }));
                }
            });
        });
}

/// Draw a dialog that asks the user if it wants to load a state file situated in the same directory as the waveform file.
pub(crate) fn draw_open_sibling_state_file_dialog(
    ctx: &egui::Context,
    dialog: OpenSiblingStateFileDialog,
    msgs: &mut Vec<Message>,
) {
    let mut do_not_show_again = dialog.do_not_show_again;
    egui::Window::new("State file detected")
            .auto_sized()
            .collapsible(false)
            .fixed_pos(ctx.content_rect().center())
            .show(ctx, |ui| {
                let label = ui.label(RichText::new("A state file was detected in the same directory as the loaded file.\nLoad state?").heading());
                ui.set_width(label.rect.width());
                ui.add_space(5.0);
                ui.checkbox(
                    &mut do_not_show_again,
                    "Remember my decision for this session",
                );
                ui.add_space(14.0);
                ui.with_layout(Layout::right_to_left(Align::TOP), |ui| {
                    // Sets the style when focused
                    ui.style_mut().visuals.widgets.active.weak_bg_fill = Color32::BLUE;
                    let load_button = ui.button("Load");
                    let dont_load_button = ui.button("Don't load");
                    ctx.memory_mut(|mem| {
                        if !matches!(mem.focused(), Some(id) if id == load_button.id || id == dont_load_button.id)
                        {
                            mem.request_focus(load_button.id);
                        }
                    });

                    if load_button.clicked() {
                        msgs.push(Message::CloseOpenSiblingStateFileDialog {
                            load_state: true,
                            do_not_show_again,
                        });
                    } else if dont_load_button.clicked() {
                        msgs.push(Message::CloseOpenSiblingStateFileDialog {
                            load_state: false,
                            do_not_show_again,
                        });
                    } else if do_not_show_again != dialog.do_not_show_again {
                        msgs.push(Message::UpdateOpenSiblingStateFileDialog(OpenSiblingStateFileDialog {
                            do_not_show_again,
                        }));
                    }
                });
            });
}

/// Draw a dialog that asks for user confirmation before re-loading a file.
/// This is triggered by a file loading event from disk.
pub(crate) fn draw_reload_waveform_dialog(
    ctx: &egui::Context,
    dialog: ReloadWaveformDialog,
    msgs: &mut Vec<Message>,
) {
    let mut do_not_show_again = dialog.do_not_show_again;
    egui::Window::new("File Change")
        .auto_sized()
        .collapsible(false)
        .fixed_pos(ctx.content_rect().center())
        .show(ctx, |ui| {
            let label = ui.label(RichText::new("File on disk has changed. Reload?").heading());
            ui.set_width(label.rect.width());
            ui.add_space(5.0);
            ui.checkbox(
                &mut do_not_show_again,
                "Remember my decision for this session",
            );
            ui.add_space(14.0);
            ui.with_layout(Layout::right_to_left(Align::TOP), |ui| {
                // Sets the style when focused
                ui.style_mut().visuals.widgets.active.weak_bg_fill = Color32::BLUE;
                let reload_button = ui.button("Reload");
                let leave_button = ui.button("Leave");
                ctx.memory_mut(|mem| {
                    if !matches!(mem.focused(), Some(id) if id == reload_button.id || id == leave_button.id)
                    {
                        mem.request_focus(reload_button.id);
                    }
                });

                if reload_button.clicked() {
                    msgs.push(Message::CloseReloadWaveformDialog {
                        reload_file: true,
                        do_not_show_again,
                    });
                } else if leave_button.clicked() {
                    msgs.push(Message::CloseReloadWaveformDialog {
                        reload_file: false,
                        do_not_show_again,
                    });
                } else if do_not_show_again != dialog.do_not_show_again {
                    msgs.push(Message::UpdateReloadWaveformDialog(ReloadWaveformDialog {
                        do_not_show_again,
                    }));
                }
            });
        });
}
