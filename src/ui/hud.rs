use crate::state::RecorderPhase;
use crate::ui::AppCoordinator;
use gpui::{
    Bounds, Context, MouseButton, Window, canvas, div, fill, point, prelude::*, px, rgb, rgba, size,
};
use std::time::Duration;

const HISTORY: usize = 64;
type Waveforms = [[f32; HISTORY]; 2];
const SILENCE: Waveforms = [[0.; HISTORY]; 2];

// 将 -60 到 0 dBFS 映射到半个胶囊的高度。
fn push_peaks(waves: &mut Waveforms, peaks: [f32; 2]) {
    for (wave, peak) in waves.iter_mut().zip(peaks) {
        wave.rotate_left(1);
        wave[HISTORY - 1] = (1. + peak.log10() / 3.).clamp(0., 1.);
    }
}

fn waveforms([system, mic]: Waveforms) -> impl IntoElement {
    canvas(
        |_, _, _| (),
        move |bounds, _, window, _| {
            let width = f32::from(bounds.size.width);
            let count = ((width / 3.).round() as usize).clamp(1, HISTORY);
            let step = width / count as f32;
            let center = bounds.center().y;
            let radius = f32::from(bounds.size.height) / 2.;
            for i in 0..count {
                // 两路共用时间轴，限制两端的柱高以贴合胶囊圆角。
                let x = bounds.left() + px(i as f32 * step + 0.5);
                let edge = i.min(count - 1 - i) as f32 * step + 0.5;
                let dx = (radius - edge).max(0.);
                let limit = (radius * radius - dx * dx).sqrt();
                let index = HISTORY - count + i;
                for (sample, up, color) in [
                    (system[index], true, 0x60A5FA70),
                    (mic[index], false, 0x34D39970),
                ] {
                    let height = px((sample * radius).min(limit));
                    if height < px(0.5) {
                        continue;
                    }
                    let y = if up { center - height } else { center };
                    let bar = Bounds::new(point(x, y), size(px(step - 1.), height));
                    window.paint_quad(fill(bar, rgba(color)));
                }
            }
        },
    )
    .absolute()
    .inset(px(2.))
}

/// 右上角悬浮计时胶囊视图：
/// - 底层窗口已注入防录屏穿透隐身（录出的画面绝无此图标）
/// - 胶囊中线叠加半透明音量波形，系统声向上、麦克风向下
/// - 鼠标指向（悬停）自动展开 `⏸ 暂停/继续` 与 `⏹ 停止` 按钮
/// - 按住计时区可随意拖拽移动位置
pub struct HudView {
    coord: AppCoordinator,
    // The border shares the HUD lifetime, including pause and failed starts.
    _border: Option<crate::platform::RegionBorder>,
    is_hovered: bool,
    waves: Waveforms,
}

impl HudView {
    pub(super) fn new(
        coord: AppCoordinator,
        border: Option<crate::platform::RegionBorder>,
        cx: &mut Context<Self>,
    ) -> Self {
        let prefs = &coord.state.read(cx).prefs;
        if prefs.record_system_audio || prefs.record_mic {
            // 只刷新胶囊，保留主面板和托盘原有的刷新频率。
            cx.spawn(async move |view, cx| {
                loop {
                    cx.background_executor()
                        .timer(Duration::from_millis(33))
                        .await;
                    if view.update(cx, Self::sample_audio).is_err() {
                        break;
                    }
                }
            })
            .detach();
        }
        Self {
            coord,
            _border: border,
            is_hovered: false,
            waves: SILENCE,
        }
    }

    fn sample_audio(&mut self, cx: &mut Context<Self>) {
        let state = self.coord.state.read(cx);
        let Some(meter) = state
            .active_controller
            .as_ref()
            .and_then(|c| c.audio_meter())
        else {
            return;
        };
        let previous = self.waves;
        let peaks = meter.take_peaks();
        if state.phase == RecorderPhase::Recording {
            push_peaks(&mut self.waves, peaks);
        } else {
            self.waves = SILENCE;
        }
        if self.waves != previous {
            cx.notify();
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
                    .relative()
                    .flex()
                    .items_center()
                    .h(px(36.0))
                    .px_2()
                    .gap_1()
                    .rounded_full()
                    .bg(rgb(0x000000))
                    .border_1()
                    .border_color(rgba(0xFFFFFF24))
                    .text_color(rgba(0xF9FAFBFF))
                    .when(phase == RecorderPhase::Recording && self.waves != SILENCE, |pill| {
                        pill.child(waveforms(self.waves))
                    })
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
                                    coord_stop.stop_recording(None, cx);
                                })
                                .child("停止"),
                        )
                    }),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn waves_share_a_timeline_and_scroll_back_to_silence() {
        let mut waves = SILENCE;
        push_peaks(&mut waves, [1., 0.]);
        push_peaks(&mut waves, [0., 0.01]);
        assert_eq!(waves[0][HISTORY - 2..], [1., 0.]);
        assert_eq!(waves[1][HISTORY - 2], 0.);
        assert!((waves[1][HISTORY - 1] - 1. / 3.).abs() < 1e-5);
        for _ in 0..HISTORY {
            push_peaks(&mut waves, [0., 0.]);
        }
        assert_eq!(waves, SILENCE);
    }
}
