use crate::config::CaptureScope;
use crate::platform;
use crate::ui::{
    AppCoordinator, LAUNCHER_HEIGHT_COLLAPSED, LAUNCHER_HEIGHT_EXPANDED, LAUNCHER_WIDTH,
};
use gpui::{Context, SharedString, Window, div, prelude::*, px, rgb, size};

/// 极简主控小面板：一个大录制按钮 + 录制范围切换 + 系统音/麦克风开关 + 折叠高级设置
pub struct LauncherView {
    coord: AppCoordinator,
}

impl LauncherView {
    pub fn new(coord: AppCoordinator) -> Self {
        Self { coord }
    }

    fn cycle_system_audio_device(&self, cx: &mut App) {
        self.coord.state.update(cx, |st, cx| {
            if st.system_audio_devices.is_empty() {
                st.prefs.system_audio_device_id = None;
            } else {
                match &st.prefs.system_audio_device_id {
                    None => {
                        st.prefs.system_audio_device_id =
                            Some(st.system_audio_devices[0].id.clone());
                    }
                    Some(curr) => {
                        let pos = st
                            .system_audio_devices
                            .iter()
                            .position(|d| &d.id == curr);
                        match pos {
                            Some(i) if i + 1 < st.system_audio_devices.len() => {
                                st.prefs.system_audio_device_id =
                                    Some(st.system_audio_devices[i + 1].id.clone());
                            }
                            _ => st.prefs.system_audio_device_id = None, // 回到系统默认
                        }
                    }
                }
            }
            let _ = st.prefs.save();
            cx.notify();
        });
    }

    fn cycle_mic_device(&self, cx: &mut App) {
        self.coord.state.update(cx, |st, cx| {
            if st.mic_devices.is_empty() {
                st.prefs.mic_device_id = None;
            } else {
                match &st.prefs.mic_device_id {
                    None => {
                        st.prefs.mic_device_id = Some(st.mic_devices[0].id.clone());
                    }
                    Some(curr) => {
                        let pos = st.mic_devices.iter().position(|d| &d.id == curr);
                        match pos {
                            Some(i) if i + 1 < st.mic_devices.len() => {
                                st.prefs.mic_device_id = Some(st.mic_devices[i + 1].id.clone());
                            }
                            _ => st.prefs.mic_device_id = None, // 回到系统默认
                        }
                    }
                }
            }
            let _ = st.prefs.save();
            cx.notify();
        });
    }
}

use gpui::App;

impl Render for LauncherView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let st = self.coord.state.read(cx);
        let scope = st.prefs.scope;
        let rec_sys_audio = st.prefs.record_system_audio;
        let rec_mic = st.prefs.record_mic;
        let fps = st.prefs.fps;
        let advanced_open = st.advanced_open;
        let display_count = st.displays.len();
        let current_display_label: SharedString = st
            .current_display()
            .map(|d| d.name.clone())
            .unwrap_or_else(|| "默认屏幕".into())
            .into();

        let sys_audio_label: SharedString = match &st.prefs.system_audio_device_id {
            None => "系统默认输出设备".into(),
            Some(id) => st
                .system_audio_devices
                .iter()
                .find(|d| &d.id == id)
                .map(|d| d.name.clone())
                .unwrap_or_else(|| "系统默认输出设备".into())
                .into(),
        };

        let mic_label: SharedString = match &st.prefs.mic_device_id {
            None => "系统默认输入设备".into(),
            Some(id) => st
                .mic_devices
                .iter()
                .find(|d| &d.id == id)
                .map(|d| d.name.clone())
                .unwrap_or_else(|| "系统默认输入设备".into())
                .into(),
        };

        let output_dir_display: SharedString = st.prefs.output_dir.display().to_string().into();
        let status_msg = st.status_message.clone();
        let error_msg = st.error_message.clone();
        let last_saved = st.last_saved_path.clone();

        let coord_rec = self.coord.clone();
        let coord_scope_full = self.coord.clone();
        let coord_scope_win = self.coord.clone();
        let coord_scope_reg = self.coord.clone();
        let coord_disp = self.coord.clone();
        let coord_sys_toggle = self.coord.clone();
        let coord_mic_toggle = self.coord.clone();
        let coord_adv = self.coord.clone();
        let coord_fps = self.coord.clone();
        let coord_dir = self.coord.clone();

        div()
            .flex()
            .flex_col()
            .size_full()
            .bg(rgb(0x131519))
            .text_color(rgb(0xF3F4F6))
            .px_4()
            .pt_4()
            .pb_3()
            .gap_3()
            // 1. 中心主录制按钮
            .child(
                div()
                    .id("btn-start-record")
                    .flex()
                    .items_center()
                    .justify_center()
                    .gap_2()
                    .w_full()
                    .h(px(50.0))
                    .rounded_xl()
                    .bg(rgb(0xDC2626))
                    .hover(|s| s.bg(rgb(0xEF4444)))
                    .active(|s| s.bg(rgb(0xB91C1C)))
                    .cursor_pointer()
                    .shadow_md()
                    .on_click(move |_, _, cx| {
                        coord_rec.trigger_record_flow(cx);
                    })
                    .child(
                        div()
                            .size(px(12.0))
                            .rounded_full()
                            .bg(rgb(0xFFFFFF)),
                    )
                    .child(
                        div()
                            .text_base()
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .child("开始录制"),
                    ),
            )
            // 2. 录制范围三段式选择器（全屏 / 窗口 / 自选矩形）
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(
                        div()
                            .flex()
                            .p_1()
                            .rounded_lg()
                            .bg(rgb(0x1E2229))
                            .gap_1()
                            .child(scope_tab_button(
                                "tab-fullscreen",
                                CaptureScope::FullScreen.label(),
                                scope == CaptureScope::FullScreen,
                                move |cx| {
                                    coord_scope_full.state.update(cx, |st, cx| {
                                        st.set_scope(CaptureScope::FullScreen);
                                        cx.notify();
                                    });
                                },
                            ))
                            .child(scope_tab_button(
                                "tab-window",
                                CaptureScope::Window.label(),
                                scope == CaptureScope::Window,
                                move |cx| {
                                    coord_scope_win.state.update(cx, |st, cx| {
                                        st.set_scope(CaptureScope::Window);
                                        cx.notify();
                                    });
                                },
                            ))
                            .child(scope_tab_button(
                                "tab-region",
                                CaptureScope::Region.label(),
                                scope == CaptureScope::Region,
                                move |cx| {
                                    coord_scope_reg.state.update(cx, |st, cx| {
                                        st.set_scope(CaptureScope::Region);
                                        cx.notify();
                                    });
                                },
                            )),
                    )
                    // 多显示器场景下才显示切屏小条（单屏保持极致简洁完全不显示）
                    .when(display_count > 1 && scope != CaptureScope::Window, |el| {
                        el.child(
                            div()
                                .id("btn-cycle-display")
                                .flex()
                                .items_center()
                                .justify_between()
                                .px_2()
                                .py_1()
                                .rounded_md()
                                .bg(rgb(0x1A1D24))
                                .hover(|s| s.bg(rgb(0x252932)))
                                .cursor_pointer()
                                .text_xs()
                                .text_color(rgb(0x9CA3AF))
                                .on_click(move |_, _, cx| {
                                    coord_disp.state.update(cx, |st, cx| {
                                        if !st.displays.is_empty() {
                                            st.prefs.selected_display_index =
                                                (st.prefs.selected_display_index + 1)
                                                    % st.displays.len();
                                            let _ = st.prefs.save();
                                        }
                                        cx.notify();
                                    });
                                })
                                .child(current_display_label)
                                .child("切换屏幕 ↻"),
                        )
                    }),
            )
            // 3. 系统声音 & 麦克风并列极简开关
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .w_full()
                    .child(toggle_pill(
                        "toggle-sys-audio",
                        "系统声音",
                        rec_sys_audio,
                        move |cx| {
                            coord_sys_toggle.state.update(cx, |st, cx| {
                                st.prefs.record_system_audio = !st.prefs.record_system_audio;
                                let _ = st.prefs.save();
                                cx.notify();
                            });
                        },
                    ))
                    .child(toggle_pill(
                        "toggle-mic",
                        "麦克风",
                        rec_mic,
                        move |cx| {
                            coord_mic_toggle.state.update(cx, |st, cx| {
                                st.prefs.record_mic = !st.prefs.record_mic;
                                let _ = st.prefs.save();
                                cx.notify();
                            });
                        },
                    )),
            )
            // 4. 录制完成或错误轻提示条（点击可直接定位刚录完的 MP4 文件）
            .when_some(error_msg, |el, msg| {
                el.child(
                    div()
                        .px_2()
                        .py_1()
                        .rounded_md()
                        .bg(rgb(0x3F1D1D))
                        .text_xs()
                        .text_color(rgb(0xFCA5A5))
                        .child(msg),
                )
            })
            .when_some(status_msg, |el, msg| {
                el.child(
                    div()
                        .id("banner-last-saved")
                        .flex()
                        .items_center()
                        .justify_between()
                        .px_2()
                        .py_1()
                        .rounded_md()
                        .bg(rgb(0x162C22))
                        .hover(|s| s.bg(rgb(0x1D3A2D)))
                        .cursor_pointer()
                        .text_xs()
                        .text_color(rgb(0x6EE7B7))
                        .on_click(move |_, _, _| {
                            if let Some(ref p) = last_saved {
                                platform::reveal_in_file_manager(p);
                            }
                        })
                        .child(msg)
                        .child("查看 ↗"),
                )
            })
            // 5. 折叠式“高级设置”（默认隐藏，不干扰日常一键开录）
            .child(
                div()
                    .id("btn-toggle-advanced")
                    .flex()
                    .items_center()
                    .justify_between()
                    .pt_1()
                    .cursor_pointer()
                    .text_xs()
                    .text_color(rgb(0x9CA3AF))
                    .hover(|s| s.text_color(rgb(0xE5E7EB)))
                    .on_click(move |_, window, cx| {
                        let now_open = coord_adv.state.update(cx, |st, cx| {
                            st.advanced_open = !st.advanced_open;
                            cx.notify();
                            st.advanced_open
                        });
                        if now_open {
                            coord_adv.refresh_devices(cx);
                            window.resize(size(px(LAUNCHER_WIDTH), px(LAUNCHER_HEIGHT_EXPANDED)));
                        } else {
                            window.resize(size(px(LAUNCHER_WIDTH), px(LAUNCHER_HEIGHT_COLLAPSED)));
                        }
                    })
                    .child(if advanced_open {
                        "▾ 高级设置（音频设备与目录）"
                    } else {
                        "▸ 高级设置"
                    }),
            )
            .when(advanced_open, |el| {
                el.child(
                    div()
                        .flex()
                        .flex_col()
                        .gap_2()
                        .p_2()
                        .rounded_lg()
                        .bg(rgb(0x1A1D23))
                        .border_1()
                        .border_color(rgb(0x282C35))
                        .text_xs()
                        .child(device_selector_row(
                            "row-sys-dev",
                            "系统音源",
                            sys_audio_label,
                            cx.listener(|this, _, _, cx| {
                                this.cycle_system_audio_device(cx);
                            }),
                        ))
                        .child(device_selector_row(
                            "row-mic-dev",
                            "麦克风源",
                            mic_label,
                            cx.listener(|this, _, _, cx| {
                                this.cycle_mic_device(cx);
                            }),
                        ))
                        .child(
                            div()
                                .id("row-fps")
                                .flex()
                                .items_center()
                                .justify_between()
                                .px_2()
                                .py_1()
                                .rounded_md()
                                .bg(rgb(0x22262E))
                                .hover(|s| s.bg(rgb(0x2C313C)))
                                .cursor_pointer()
                                .on_click(move |_, _, cx| {
                                    coord_fps.state.update(cx, |st, cx| {
                                        st.prefs.fps = if st.prefs.fps == 60 { 30 } else { 60 };
                                        let _ = st.prefs.save();
                                        cx.notify();
                                    });
                                })
                                .child(div().text_color(rgb(0x9CA3AF)).child("录制帧率"))
                                .child(
                                    div()
                                        .text_color(rgb(0xF3F4F6))
                                        .child(format!("{fps} FPS ⇄")),
                                ),
                        )
                        .child(
                            div()
                                .id("row-output-dir")
                                .flex()
                                .items_center()
                                .justify_between()
                                .px_2()
                                .py_1()
                                .rounded_md()
                                .bg(rgb(0x22262E))
                                .hover(|s| s.bg(rgb(0x2C313C)))
                                .cursor_pointer()
                                .on_click(move |_, _, cx| {
                                    let dir = coord_dir.state.read(cx).prefs.output_dir.clone();
                                    let _ = std::fs::create_dir_all(&dir);
                                    platform::reveal_in_file_manager(&dir);
                                })
                                .child(
                                    div()
                                        .overflow_hidden()
                                        .text_color(rgb(0x9CA3AF))
                                        .child(output_dir_display),
                                )
                                .child(div().text_color(rgb(0x60A5FA)).child("打开")),
                        ),
                )
            })
    }
}

fn scope_tab_button(
    id: &'static str,
    label: &'static str,
    active: bool,
    on_press: impl Fn(&mut App) + 'static,
) -> impl IntoElement {
    div()
        .id(id)
        .flex_1()
        .flex()
        .items_center()
        .justify_center()
        .py_1()
        .rounded_md()
        .cursor_pointer()
        .text_xs()
        .font_weight(gpui::FontWeight::MEDIUM)
        .when(active, |s| s.bg(rgb(0x323844)).text_color(rgb(0xFFFFFF)))
        .when(!active, |s| {
            s.text_color(rgb(0x9CA3AF))
                .hover(|h| h.text_color(rgb(0xE5E7EB)))
        })
        .on_click(move |_, _, cx| on_press(cx))
        .child(label)
}

fn toggle_pill(
    id: &'static str,
    label: &'static str,
    enabled: bool,
    on_press: impl Fn(&mut App) + 'static,
) -> impl IntoElement {
    div()
        .id(id)
        .flex_1()
        .flex()
        .items_center()
        .justify_between()
        .px_3()
        .py_2()
        .rounded_lg()
        .cursor_pointer()
        .border_1()
        .when(enabled, |s| {
            s.bg(rgb(0x1E293B))
                .border_color(rgb(0x3B82F6))
                .text_color(rgb(0xF8FAFC))
        })
        .when(!enabled, |s| {
            s.bg(rgb(0x1B1E24))
                .border_color(rgb(0x282C35))
                .text_color(rgb(0x9CA3AF))
        })
        .on_click(move |_, _, cx| on_press(cx))
        .child(div().text_xs().child(label))
        .child(
            div()
                .size(px(8.0))
                .rounded_full()
                .bg(if enabled { rgb(0x3B82F6) } else { rgb(0x4B5563) }),
        )
}

fn device_selector_row(
    id: &'static str,
    title: &'static str,
    value: SharedString,
    on_click: impl Fn(&gpui::ClickEvent, &mut Window, &mut App) + 'static,
) -> impl IntoElement {
    div()
        .id(id)
        .flex()
        .items_center()
        .justify_between()
        .gap_2()
        .px_2()
        .py_1()
        .rounded_md()
        .bg(rgb(0x22262E))
        .hover(|s| s.bg(rgb(0x2C313C)))
        .cursor_pointer()
        .on_click(on_click)
        .child(div().flex_none().text_color(rgb(0x9CA3AF)).child(title))
        .child(
            div()
                .overflow_hidden()
                .text_color(rgb(0xF3F4F6))
                .child(format!("{value} ▾")),
        )
}
