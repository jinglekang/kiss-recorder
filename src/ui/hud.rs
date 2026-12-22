use crate::state::RecorderPhase;
use crate::ui::AppCoordinator;
use gpui::{Context, MouseButton, Window, div, prelude::*, px, rgba};

/// 右上角悬浮计时胶囊视图：
/// - 底层窗口已注入防录屏穿透隐身（录出的画面绝无此图标）
/// - 平时极简窄胶囊仅显示 `● 00:12`
/// - 鼠标指向（悬停）自动展开 `⏸ 暂停/继续` 与 `⏹ 停止` 按钮
/// - 按住计时区可随意拖拽移动位置
pub struct HudView {
    coord: AppCoordinator,
    is_hovered: bool,
}

impl HudView {
    pub fn new(coord: AppCoordinator) -> Self {
        Self {
            coord,
            is_hovered: false,
        }
    }
}

impl Render for HudView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (phase, timer_text) = {
            let st = self.coord.state.read(cx);
            (st.phase, st.format_elapsed_mm_ss())
        };
        let is_paused = phase == RecorderPhase::Paused;
        let show_controls = self.is_hovered;

        let coord_pause = self.coord.clone();
        let coord_stop = self.coord.clone();

        // 外层透明容器靠右对齐，使悬停展开时胶囊向左自然舒展，右边缘锚定不抖动
        div()
            .flex()
            .items_center()
            .justify_end()
            .size_full()
            .pr_1()
            .child(
                div()
                    .id("hud-pill-container")
                    .flex()
                    .items_center()
                    .h(px(36.0))
                    .px_2()
                    .gap_1()
                    .rounded_full()
                    .bg(rgba(0x14171CE6))
                    .border_1()
                    .border_color(rgba(0xFFFFFF24))
                    .shadow_md()
                    .text_color(rgba(0xF9FAFBFF))
                    .on_hover(cx.listener(|this, hovered: &bool, _, cx| {
                        if this.is_hovered != *hovered {
                            this.is_hovered = *hovered;
                            cx.notify();
                        }
                    }))
                    // 左侧可拖拽区域：录制状态指示灯 + 等宽计时器
                    .child(
                        div()
                            .id("hud-drag-handle")
                            .window_control_area(gpui::WindowControlArea::Drag)
                            .flex()
                            .items_center()
                            .gap_1()
                            .cursor_move()
                            .on_mouse_down(MouseButton::Left, |_, window, _| {
                                window.start_window_move();
                            })
                            .child(
                                div()
                                    .size(px(10.0))
                                    .rounded_full()
                                    .bg(if is_paused {
                                        rgba(0xF59E0BFF) // 暂停琥珀黄
                                    } else {
                                        rgba(0xEF4444FF) // 录制红点
                                    }),
                            )
                            .child(
                                div()
                                    .text_sm()
                                    .font_weight(gpui::FontWeight::SEMIBOLD)
                                    .child(timer_text),
                            ),
                    )
                    // 鼠标指向（悬停）时平滑展开暂停/继续与停止按钮
                    .when(show_controls, |pill| {
                        pill.child(
                            div()
                                .w(px(1.0))
                                .h(px(16.0))
                                .bg(rgba(0xFFFFFF26)),
                        )
                        .child(
                            div()
                                .id("hud-btn-pause-resume")
                                .flex()
                                .items_center()
                                .justify_center()
                                .px_2()
                                .h(px(24.0))
                                .rounded_full()
                                .bg(rgba(0xFFFFFF18))
                                .hover(|s| s.bg(rgba(0xFFFFFF30)))
                                .cursor_pointer()
                                .text_xs()
                                .on_click(move |_, _, cx| {
                                    coord_pause.toggle_pause_resume(cx);
                                })
                                .child(if is_paused { "继续" } else { "暂停" }),
                        )
                        .child(
                            div()
                                .id("hud-btn-stop")
                                .flex()
                                .items_center()
                                .justify_center()
                                .px_2()
                                .h(px(24.0))
                                .rounded_full()
                                .bg(rgba(0xDC2626E6))
                                .hover(|s| s.bg(rgba(0xEF4444FF)))
                                .cursor_pointer()
                                .text_xs()
                                .font_weight(gpui::FontWeight::MEDIUM)
                                .on_click(move |_, _, cx| {
                                    coord_stop.stop_recording(false, cx);
                                })
                                .child("停止"),
                        )
                    }),
            )
    }
}
