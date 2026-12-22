use crate::config::CaptureScope;
use crate::platform;
use crate::ui::AppCoordinator;
use gpui::{
    Anchor, App, Context, MouseButton, SharedString, Window, anchored, deferred, div, point,
    prelude::*, px, rgb, rgba, size,
};

pub(super) const TITLE: &str = "极简录屏";
pub(super) const BACKGROUND: u32 = 0x131519;
const FOREGROUND: u32 = 0xF3F4F6;

#[cfg(target_os = "windows")]
pub(super) const TITLEBAR_HEIGHT: f32 = 32.0;

#[cfg(target_os = "windows")]
fn titlebar() -> impl IntoElement {
    use gpui::WindowControlArea;

    // Windows 原生标题栏会为禁用的最大化按钮留位。只绘制需要的两个按钮，
    // 通过 GPUI 的系统命中区域保留原有拖动、最小化和关闭流程。
    let button = |label: &'static str, icon: &'static str, area: WindowControlArea| {
        let close = area == WindowControlArea::Close;
        div()
            .id(label)
            .role(gpui::Role::Button)
            .aria_label(label)
            .window_control_area(area)
            .flex()
            .items_center()
            .justify_center()
            .w(px(46.0))
            .h_full()
            .font_family("Segoe MDL2 Assets")
            .text_size(px(10.0))
            .hover(move |s| s.bg(rgb(if close { 0xC42B1C } else { 0x282C35 })))
            .active(move |s| s.bg(rgb(if close { 0xA52215 } else { 0x323844 })))
            .child(icon)
    };

    div()
        .flex_none()
        .flex()
        .w_full()
        .h(px(TITLEBAR_HEIGHT))
        .child(
            div()
                .window_control_area(WindowControlArea::Drag)
                .flex_1()
                .flex()
                .items_center()
                .pl_4()
                .gap_2()
                .text_xs()
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_center()
                        .size(px(14.0))
                        .rounded_full()
                        .border_1()
                        .border_color(rgb(0xE1E6F0))
                        .child(div().size(px(6.0)).rounded_full().bg(rgb(0xEF4444))),
                )
                .child(TITLE),
        )
        .child(button("最小化", "\u{e921}", WindowControlArea::Min))
        .child(button("关闭", "\u{e8bb}", WindowControlArea::Close))
}

/// 当前展开的下拉菜单标识
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ActiveDropdown {
    SystemAudio,
    Microphone,
    Display,
}

/// 下拉框单条选项
struct DropdownOption {
    id: Option<String>,
    label: SharedString,
    selected: bool,
}

/// 极简主控小面板：一个大录制按钮 + 录制范围切换 + 系统音/麦克风开关 + 折叠高级设置（带原生悬浮下拉框）
pub struct LauncherView {
    coord: AppCoordinator,
    open_dropdown: Option<ActiveDropdown>,
}

impl LauncherView {
    pub fn new(coord: AppCoordinator) -> Self {
        Self {
            coord,
            open_dropdown: None,
        }
    }

    fn toggle_dropdown(&mut self, target: ActiveDropdown, cx: &mut Context<Self>) {
        if self.open_dropdown == Some(target) {
            self.open_dropdown = None;
        } else {
            self.coord.refresh_devices(cx);
            self.open_dropdown = Some(target);
        }
        cx.notify();
    }

    fn close_dropdown(&mut self, cx: &mut Context<Self>) {
        if self.open_dropdown.is_some() {
            self.open_dropdown = None;
            cx.notify();
        }
    }

    /// 渲染带悬浮弹层与滚轮支持的下拉选择框
    fn render_device_dropdown<
        T: Fn(&mut Self, Option<String>, &mut Context<Self>) + Clone + 'static,
    >(
        &self,
        row_title: &'static str,
        trigger_id: &'static str,
        menu_scroll_id: &'static str,
        dropdown_kind: ActiveDropdown,
        current_label: SharedString,
        options: Vec<DropdownOption>,
        on_select: T,
        cx: &Context<Self>,
    ) -> impl IntoElement + use<T> {
        let read_only = options.is_empty();
        let is_open = !read_only && self.open_dropdown == Some(dropdown_kind);

        div()
            .flex()
            .items_center()
            .justify_between()
            .gap_2()
            .w_full()
            .child(
                div()
                    .flex_none()
                    .w(px(56.0))
                    .text_color(rgb(0x9CA3AF))
                    .child(row_title),
            )
            .child(
                div()
                    .relative()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_w_0()
                    // 下拉触发框本体
                    .child(
                        div()
                            .id(trigger_id)
                            .role(gpui::Role::ComboBox)
                            .aria_label(row_title)
                            .aria_value(current_label.clone())
                            .aria_expanded(is_open)
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap_1()
                            .w_full()
                            .h(px(28.0))
                            .px_2()
                            .rounded_md()
                            .bg(rgb(0x22262E))
                            .border_1()
                            .border_color(rgb(0x2F3542))
                            .when(is_open, |s| s.border_color(rgb(0x3B82F6)).bg(rgb(0x262B36)))
                            .when(!read_only && !is_open, |s| {
                                s.hover(|h| h.bg(rgb(0x2A2F3A)).border_color(rgb(0x3F4758)))
                            })
                            .when(read_only, |s| s.aria_description("只读"))
                            .when(!read_only, |s| {
                                s.cursor_pointer().on_click(cx.listener(move |this, _, _, cx| {
                                    this.toggle_dropdown(dropdown_kind, cx);
                                }))
                            })
                            .child(
                                div()
                                    .flex_1()
                                    .overflow_hidden()
                                    .truncate()
                                    .text_color(rgb(if read_only { 0x9CA3AF } else { FOREGROUND }))
                                    .child(current_label),
                            )
                            .child(
                                div()
                                    .flex_none()
                                    .text_color(rgb(if read_only { 0x6B7280 } else { 0x9CA3AF }))
                                    .child(if is_open { "▴" } else { "▾" }),
                            ),
                    )
                    // 悬浮下拉选项弹层（通过 deferred 置于顶层绘制，anchored 自动贴边防裁切）
                    .when(is_open, |wrap| {
                        let menu_items =
                            options.into_iter().enumerate().map(|(idx, opt)| {
                                let on_pick = on_select.clone();
                                let chosen_id = opt.id;
                                let is_sel = opt.selected;
                                div()
                                    .id((menu_scroll_id, idx))
                                    .flex()
                                    .items_center()
                                    .gap_2()
                                    .w_full()
                                    .px_2()
                                    .py_1()
                                    .rounded_sm()
                                    .cursor_pointer()
                                    .when(is_sel, |s| {
                                        s.bg(rgb(0x1E3A5F)).text_color(rgb(0xFFFFFF))
                                    })
                                    .when(!is_sel, |s| {
                                        s.text_color(rgb(0xE5E7EB))
                                            .hover(|h| h.bg(rgb(0x2B313E)))
                                    })
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        on_pick(this, chosen_id.clone(), cx);
                                        this.open_dropdown = None;
                                        cx.notify();
                                    }))
                                    .child(
                                        div()
                                            .flex_none()
                                            .w(px(12.0))
                                            .text_color(rgb(0x60A5FA))
                                            .child(if is_sel { "✓" } else { "" }),
                                    )
                                    .child(
                                        div()
                                            .flex_1()
                                            .overflow_hidden()
                                            .truncate()
                                            .child(opt.label),
                                    )
                            });

                        wrap.child(
                            deferred(
                                anchored()
                                    .anchor(Anchor::TopLeft)
                                    .offset(point(px(0.0), px(4.0)))
                                    .snap_to_window_with_margin(px(10.0))
                                    .child(
                                        div()
                                            .id(menu_scroll_id)
                                            .occlude()
                                            .flex()
                                            .flex_col()
                                            .w(px(236.0))
                                            .max_h(px(164.0))
                                            .overflow_y_scroll()
                                            .p_1()
                                            .gap_0p5()
                                            .rounded_lg()
                                            .bg(rgb(0x1D2129))
                                            .border_1()
                                            .border_color(rgb(0x3B4252))
                                            .shadow_lg()
                                            .text_xs()
                                            .children(menu_items),
                                    ),
                            )
                            .with_priority(10),
                        )
                    }),
            )
    }

    fn recording_controls(&self, paused: bool, cx: &App) -> gpui::Div {
        let pause = self.coord.clone();
        let stop = self.coord.clone();
        let (label, icon): (&str, &[u8]) = if paused {
            ("继续录制", include_bytes!("../../assets/icons/play.svg"))
        } else {
            ("暂停录制", include_bytes!("../../assets/icons/pause.svg"))
        };
        let stop_icon = include_bytes!("../../assets/icons/stop.svg");
        let button = |id: &'static str, label: &'static str, icon: &[u8]| {
            div()
                .id(id)
                .role(gpui::Role::Button)
                .aria_label(label)
                .flex_1()
                .flex()
                .items_center()
                .justify_center()
                .gap_1p5()
                .h(px(46.))
                .rounded_xl()
                .border_1()
                .cursor_pointer()
                .text_sm()
                .text_color(rgb(0xFFFFFF))
                .font_weight(gpui::FontWeight::SEMIBOLD)
                .whitespace_nowrap()
                .child(
                    gpui::svg()
                        .data(icon)
                        .size(px(16.))
                        .text_color(rgb(0xFFFFFF)),
                )
                .child(label)
        };

        let dot_color = if paused { 0xF59E0B } else { 0xEF4444 };
        let status = div()
            .flex()
            .items_center()
            .gap_2()
            .text_xs()
            .text_color(rgb(0xC1C7D0))
            .child(div().size(px(8.)).rounded_full().bg(rgb(dot_color)))
            .child(if paused { "已暂停" } else { "录制中" });
        let timer = div()
            .text_size(px(40.))
            .line_height(px(48.))
            .font_weight(gpui::FontWeight::SEMIBOLD)
            .font_features(gpui::FontFeatures(vec![("tnum".into(), 1)].into()))
            .child(self.coord.state.read(cx).format_elapsed_mm_ss());

        div()
            .flex_none()
            .flex()
            .flex_col()
            .items_center()
            .w_full()
            .p_4()
            .gap_4()
            .child(
                div()
                    .flex()
                    .flex_col()
                    .items_center()
                    .gap_1()
                    .child(status)
                    .child(timer),
            )
            .child(
                div()
                    .flex()
                    .w_full()
                    .gap_3()
                    .child(
                        button("pause", label, icon)
                            .bg(rgb(0x222730))
                            .border_color(rgb(0x323844))
                            .hover(|s| s.bg(rgb(0x303642)))
                            .active(|s| s.bg(rgb(0x1B1E24)))
                            .on_click(move |_, _, cx| pause.toggle_pause_resume(cx)),
                    )
                    .child(
                        button("stop", "停止并保存", stop_icon)
                            .bg(rgb(0xDC2626))
                            .border_color(rgba(0xFFFFFF0F))
                            .hover(|s| s.bg(rgb(0xEF4444)))
                            .active(|s| s.bg(rgb(0xB91C1C)))
                            .on_click(move |_, _, cx| stop.stop_recording(None, cx)),
                    ),
            )
    }

    fn setup_controls(&self, cx: &mut Context<Self>) -> gpui::Div {
        let authorizing = self.coord.state.read(cx).phase == crate::state::RecorderPhase::Authorizing;
        let (
            scope,
            rec_sys_audio,
            rec_mic,
            fps,
            advanced_open,
            display_count,
            selected_display_idx,
            current_display_label,
            display_options,
            sys_audio_label,
            sys_audio_options,
            mic_label,
            mic_options,
            output_dir_display,
            status_msg,
            error_msg,
            last_saved,
        ) = {
            let st = self.coord.state.read(cx);
            let scope = st.prefs.scope;
            let rec_sys_audio = st.prefs.record_system_audio;
            let rec_mic = st.prefs.record_mic;
            let fps = st.prefs.fps;
            let advanced_open = st.advanced_open;
            let display_count = st.displays.len();
            let selected_display_idx = st.prefs.selected_display_index;
            let current_display_label: SharedString = st
                .current_display()
                .map(|d| d.name.clone())
                .unwrap_or_else(|| "默认屏幕".into())
                .into();

            let display_options: Vec<DropdownOption> = st
                .displays
                .iter()
                .enumerate()
                .map(|(i, d)| DropdownOption {
                    id: Some(i.to_string()),
                    label: d.name.clone().into(),
                    selected: i == selected_display_idx,
                })
                .collect();

            let (sys_audio_label, sys_audio_options) = if cfg!(target_os = "macos") {
                // ScreenCaptureKit 只提供系统混音，空选项让同一控件以只读状态显示。
                ("系统混音（不区分输出设备）".into(), Vec::new())
            } else {
                let sys_selected_id = st.prefs.system_audio_device_id.clone();
                let sys_audio_label: SharedString = match &sys_selected_id {
                    None => "系统默认输出设备".into(),
                    Some(id) => st
                        .system_audio_devices
                        .iter()
                        .find(|d| &d.id == id)
                        .map(|d| d.name.clone())
                        .unwrap_or_else(|| "系统默认输出设备".into())
                        .into(),
                };
                let mut sys_audio_options = Vec::with_capacity(st.system_audio_devices.len() + 1);
                sys_audio_options.push(DropdownOption {
                    id: None,
                    label: "系统默认输出设备（推荐）".into(),
                    selected: sys_selected_id.is_none(),
                });
                for dev in &st.system_audio_devices {
                    let title = if dev.is_default {
                        format!("{} (默认)", dev.name)
                    } else {
                        dev.name.clone()
                    };
                    sys_audio_options.push(DropdownOption {
                        id: Some(dev.id.clone()),
                        label: title.into(),
                        selected: sys_selected_id.as_deref() == Some(dev.id.as_str()),
                    });
                }
                (sys_audio_label, sys_audio_options)
            };

            let mic_selected_id = st.prefs.mic_device_id.clone();
            let mic_label: SharedString = match &mic_selected_id {
                None => "系统默认输入设备".into(),
                Some(id) => st
                    .mic_devices
                    .iter()
                    .find(|d| &d.id == id)
                    .map(|d| d.name.clone())
                    .unwrap_or_else(|| "系统默认输入设备".into())
                    .into(),
            };
            let mut mic_options = Vec::with_capacity(st.mic_devices.len() + 1);
            mic_options.push(DropdownOption {
                id: None,
                label: "系统默认输入设备（推荐）".into(),
                selected: mic_selected_id.is_none(),
            });
            for dev in &st.mic_devices {
                let title = if dev.is_default {
                    format!("{} (默认)", dev.name)
                } else {
                    dev.name.clone()
                };
                mic_options.push(DropdownOption {
                    id: Some(dev.id.clone()),
                    label: title.into(),
                    selected: mic_selected_id.as_deref() == Some(dev.id.as_str()),
                });
            }

            (
                scope,
                rec_sys_audio,
                rec_mic,
                fps,
                advanced_open,
                display_count,
                selected_display_idx,
                current_display_label,
                display_options,
                sys_audio_label,
                sys_audio_options,
                mic_label,
                mic_options,
                SharedString::from(st.prefs.output_dir.display().to_string()),
                st.status_message.clone(),
                st.error_message.clone(),
                st.last_saved_path.clone(),
            )
        };

        let _ = selected_display_idx;
        let has_open_dropdown = self.open_dropdown.is_some();

        let coord_rec = self.coord.clone();
        let coord_scope_full = self.coord.clone();
        let coord_scope_win = self.coord.clone();
        let coord_scope_reg = self.coord.clone();
        let coord_sys_toggle = self.coord.clone();
        let coord_mic_toggle = self.coord.clone();
        let coord_fps_60 = self.coord.clone();
        let coord_fps_30 = self.coord.clone();
        let coord_dir = self.coord.clone();

        let display_dropdown = if display_count > 1 {
            Some(self.render_device_dropdown(
                "显示器",
                "select-display-trigger",
                "select-display-menu",
                ActiveDropdown::Display,
                current_display_label,
                display_options,
                |this, chosen, cx| {
                    if let Some(idx_str) = chosen
                        && let Ok(idx) = idx_str.parse::<usize>()
                    {
                        this.coord.state.update(cx, |st, cx| {
                            if idx < st.displays.len() {
                                st.prefs.selected_display_index = idx;
                                let _ = st.prefs.save();
                            }
                            cx.notify();
                        });
                    }
                },
                cx,
            ))
        } else {
            None
        };

        let sys_audio_dropdown = if advanced_open {
            Some(self.render_device_dropdown(
                "系统音源",
                "select-sys-audio-trigger",
                "select-sys-audio-menu",
                ActiveDropdown::SystemAudio,
                sys_audio_label,
                sys_audio_options,
                |this, chosen_device_id, cx| {
                    this.coord.state.update(cx, |st, cx| {
                        st.prefs.system_audio_device_id = chosen_device_id;
                        let _ = st.prefs.save();
                        cx.notify();
                    });
                },
                cx,
            ))
        } else {
            None
        };

        let mic_dropdown = if advanced_open {
            Some(self.render_device_dropdown(
                "麦克风源",
                "select-mic-trigger",
                "select-mic-menu",
                ActiveDropdown::Microphone,
                mic_label,
                mic_options,
                |this, chosen_device_id, cx| {
                    this.coord.state.update(cx, |st, cx| {
                        st.prefs.mic_device_id = chosen_device_id;
                        let _ = st.prefs.save();
                        cx.notify();
                    });
                },
                cx,
            ))
        } else {
            None
        };

        div()
            .relative()
            .flex_none()
            .flex()
            .flex_col()
            .w_full()
            .p_4()
            .gap_3()
            // 当任一下拉框打开时，挂载全窗口透明遮罩拦截外部点击以自动收起菜单
            .when(has_open_dropdown, |root| {
                root.child(
                    deferred(
                        div()
                            .id("dropdown-click-outside-backdrop")
                            .occlude()
                            .absolute()
                            .inset_0()
                            .bg(rgba(0x00000001))
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, _, _, cx| {
                                    this.close_dropdown(cx);
                                }),
                            )
                            .on_mouse_down(
                                MouseButton::Right,
                                cx.listener(|this, _, _, cx| {
                                    this.close_dropdown(cx);
                                }),
                            ),
                    )
                    .with_priority(5),
                )
            })
            // 1. 中心主录制按钮
            .child(
                div()
                    .id("btn-start-record")
                    .flex_none()
                    .flex()
                    .items_center()
                    .justify_center()
                    .gap_2()
                    .w_full()
                    .h(px(50.0))
                    .rounded_xl()
                    .bg(rgb(0xDC2626))
                    .when(!authorizing, |s| {
                        s.hover(|s| s.bg(rgb(0xEF4444)))
                            .active(|s| s.bg(rgb(0xB91C1C)))
                            .cursor_pointer()
                            .on_click(move |_, _, cx| coord_rec.trigger_record_flow(cx))
                    })
                    .when(authorizing, |s| s.opacity(0.65))
                    .shadow_md()
                    .child(div().size(px(12.0)).rounded_full().bg(rgb(0xFFFFFF)))
                    .child(
                        div()
                            .text_base()
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .child(if authorizing { "等待授权…" } else { "开始录制" }),
                    ),
            )
            // 2. 录制范围三段式选择器（全屏 / 窗口 / 自选矩形）
            .child(
                div()
                    .flex_none()
                    .flex()
                    .flex_col()
                    .gap_3()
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
                    // 多显示器场景下提供屏幕下拉框（单屏自动隐藏）
                    .when_some(display_dropdown, |el, dd| {
                        el.child(div().text_xs().child(dd))
                    }),
            )
            // 3. 系统声音 & 麦克风并列极简开关
            .child(
                div()
                    .flex_none()
                    .flex()
                    .items_center()
                    .gap_3()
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
                        move |cx| coord_mic_toggle.toggle_microphone(cx),
                    )),
            )
            // 4. 录制完成或错误轻提示条
            .when_some(error_msg, |el, msg| {
                el.child(
                    div()
                        .flex_none()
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
                        .flex_none()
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
                        .child(div().min_w_0().truncate().child(msg))
                        .child(div().flex_none().child("查看 ↗")),
                )
            })
            // 5. 折叠式“高级设置”（默认隐藏）
            .child(
                div()
                    .id("btn-toggle-advanced")
                    .flex_none()
                    .flex()
                    .items_center()
                    .justify_between()
                    .cursor_pointer()
                    .text_xs()
                    .text_color(rgb(0x9CA3AF))
                    .hover(|s| s.text_color(rgb(0xE5E7EB)))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.open_dropdown = None;
                        let now_open = this.coord.state.update(cx, |st, cx| {
                            st.advanced_open = !st.advanced_open;
                            cx.notify();
                            st.advanced_open
                        });
                        if now_open {
                            this.coord.refresh_devices(cx);
                        }
                    }))
                    .child(if advanced_open {
                        "▾ 高级设置（音源、帧率与目录）"
                    } else {
                        "▸ 高级设置"
                    }),
            )
            .when(advanced_open, |el| {
                el.child(
                    div()
                        .flex_none()
                        .flex()
                        .flex_col()
                        .gap_3()
                        .p_3()
                        .rounded_lg()
                        .bg(rgb(0x1A1D23))
                        .border_1()
                        .border_color(rgb(0x282C35))
                        .text_xs()
                        .when_some(sys_audio_dropdown, |card, dd| card.child(dd))
                        .when_some(mic_dropdown, |card, dd| card.child(dd))
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .justify_between()
                                .gap_2()
                                .w_full()
                                .child(
                                    div()
                                        .flex_none()
                                        .w(px(56.0))
                                        .text_color(rgb(0x9CA3AF))
                                        .child("录制帧率"),
                                )
                                .child(
                                    div()
                                        .flex_1()
                                        .flex()
                                        .p_0p5()
                                        .gap_1()
                                        .rounded_md()
                                        .bg(rgb(0x22262E))
                                        .border_1()
                                        .border_color(rgb(0x2F3542))
                                        .child(scope_tab_button(
                                            "fps-60",
                                            "60 FPS",
                                            fps == 60,
                                            move |cx| {
                                                coord_fps_60.state.update(cx, |st, cx| {
                                                    st.prefs.fps = 60;
                                                    let _ = st.prefs.save();
                                                    cx.notify();
                                                });
                                            },
                                        ))
                                        .child(scope_tab_button(
                                            "fps-30",
                                            "30 FPS",
                                            fps == 30,
                                            move |cx| {
                                                coord_fps_30.state.update(cx, |st, cx| {
                                                    st.prefs.fps = 30;
                                                    let _ = st.prefs.save();
                                                    cx.notify();
                                                });
                                            },
                                        )),
                                ),
                        )
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .justify_between()
                                .gap_2()
                                .w_full()
                                .child(
                                    div()
                                        .flex_none()
                                        .w(px(56.0))
                                        .text_color(rgb(0x9CA3AF))
                                        .child("保存目录"),
                                )
                                .child(
                                    div()
                                        .id("row-output-dir")
                                        .flex_1()
                                        .min_w_0()
                                        .flex()
                                        .items_center()
                                        .justify_between()
                                        .gap_2()
                                        .h(px(28.0))
                                        .px_2()
                                        .rounded_md()
                                        .bg(rgb(0x22262E))
                                        .border_1()
                                        .border_color(rgb(0x2F3542))
                                        .hover(|s| s.bg(rgb(0x2A2F3A)))
                                        .cursor_pointer()
                                        .on_click(move |_, _, cx| {
                                            let dir =
                                                coord_dir.state.read(cx).prefs.output_dir.clone();
                                            let _ = std::fs::create_dir_all(&dir);
                                            platform::reveal_in_file_manager(&dir);
                                        })
                                        .child(
                                            div()
                                                .flex_1()
                                                .min_w_0()
                                                .overflow_hidden()
                                                .truncate()
                                                .text_color(rgb(0xD1D5DB))
                                                .child(output_dir_display),
                                        )
                                        .child(
                                            div()
                                                .flex_none()
                                                .text_color(rgb(0x60A5FA))
                                                .child("打开"),
                                        ),
                                ),
                        ),
                )
            })
    }
}

impl Render for LauncherView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        use crate::state::RecorderPhase;
        let frame = div()
            .size_full()
            .flex()
            .flex_col()
            .bg(rgb(BACKGROUND))
            .text_color(rgb(FOREGROUND));
        #[cfg(target_os = "windows")]
        let frame = frame.child(titlebar());

        let phase = self.coord.state.read(cx).phase;
        let content = if matches!(phase, RecorderPhase::Recording | RecorderPhase::Paused) {
            self.recording_controls(phase == RecorderPhase::Paused, cx)
        } else {
            self.setup_controls(cx)
        };

        // 内容下沿已包含自绘标题栏及内边距，长提示只滚动正文。
        let panel = div()
            .on_children_prepainted(|children, window, cx| {
                let Some(content) = children.first() else {
                    return;
                };
                let viewport = window.viewport_size();
                let mut height = content.bottom();
                if height > viewport.height
                    && let Some(display) = window.display(cx)
                {
                    let available = display.visible_bounds().bottom() - window.bounds().top();
                    height = height.min(available.max(viewport.height));
                }
                let height = window.pixel_snap(height);
                if height != window.pixel_snap(viewport.height) {
                    window.defer(cx, move |window, _| {
                        window.resize(size(viewport.width, height));
                    });
                }
            })
            .id("launcher-content")
            .flex_1()
            .min_h_0()
            .flex()
            .flex_col()
            .overflow_y_scroll()
            .child(content);
        frame.child(panel)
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
