use crate::config::align_even_dimension;
use crate::state::{CaptureTarget, DesktopWindowInfo, RecorderPhase};
use crate::ui::AppCoordinator;
use gpui::{
    Context, FocusHandle, KeyDownEvent, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent,
    Pixels, Point, Window, div, point, prelude::*, px, rgba,
};

/// 全屏透明选窗 / 自选矩形遮罩层：
/// - 窗口模式：鼠标悬停实时高亮桌面目标窗口并显示标题尺寸，单击立即锁定窗口句柄开始动态跟随录制
/// - 自选矩形模式：鼠标按下拖拽实时绘制偶数像素对齐选区框，松开即刻开始录制
pub struct PickerOverlayView {
    coord: AppCoordinator,
    focus_handle: FocusHandle,
    hovered_window: Option<DesktopWindowInfo>,
    drag_start: Option<Point<Pixels>>,
    drag_current: Option<Point<Pixels>>,
}

impl PickerOverlayView {
    pub fn new(coord: AppCoordinator, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let focus_handle = cx.focus_handle();
        focus_handle.focus(window, cx);
        Self {
            coord,
            focus_handle,
            hovered_window: None,
            drag_start: None,
            drag_current: None,
        }
    }

    fn current_drag_rect(&self) -> Option<(f32, f32, f32, f32)> {
        let (Some(a), Some(b)) = (self.drag_start, self.drag_current) else {
            return None;
        };
        let ax = f32::from(a.x);
        let ay = f32::from(a.y);
        let bx = f32::from(b.x);
        let by = f32::from(b.y);
        let x = ax.min(bx).max(0.0);
        let y = ay.min(by).max(0.0);
        let w = (ax - bx).abs();
        let h = (ay - by).abs();
        Some((x, y, w, h))
    }

    fn handle_mouse_move(
        &mut self,
        event: &MouseMoveEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let phase = self.coord.state.read(cx).phase;
        if phase == RecorderPhase::PickingRegion {
            if self.drag_start.is_some() {
                self.drag_current = Some(event.position);
                cx.notify();
            }
            return;
        }

        if phase == RecorderPhase::PickingWindow {
            let win_origin = window.bounds().origin;
            let global_x = (f32::from(win_origin.x) + f32::from(event.position.x)).round() as i32;
            let global_y = (f32::from(win_origin.y) + f32::from(event.position.y)).round() as i32;

            let hit = {
                let st = self.coord.state.read(cx);
                st.candidate_windows
                    .iter()
                    .find(|w| {
                        global_x >= w.x
                            && global_x <= w.x + w.width as i32
                            && global_y >= w.y
                            && global_y <= w.y + w.height as i32
                    })
                    .cloned()
            };

            if self.hovered_window != hit {
                self.hovered_window = hit;
                cx.notify();
            }
        }
    }

    fn handle_left_down(
        &mut self,
        event: &MouseDownEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let phase = self.coord.state.read(cx).phase;
        if phase == RecorderPhase::PickingRegion {
            self.drag_start = Some(event.position);
            self.drag_current = Some(event.position);
            cx.notify();
        } else if phase == RecorderPhase::PickingWindow
            && let Some(target_win) = self.hovered_window.clone()
        {
            let scale = self
                .coord
                .state
                .read(cx)
                .current_display()
                .map(|d| d.scale_factor)
                .unwrap_or(1.0);
            let phys_w = align_even_dimension((target_win.width as f32 * scale).round() as u32, 64);
            let phys_h =
                align_even_dimension((target_win.height as f32 * scale).round() as u32, 64);

            self.coord.begin_recording(
                CaptureTarget::Window {
                    window_id: target_win.id,
                    title: target_win.title,
                    initial_width: phys_w,
                    initial_height: phys_h,
                },
                cx,
            );
        }
    }

    fn handle_left_up(
        &mut self,
        event: &MouseUpEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let phase = self.coord.state.read(cx).phase;
        if phase != RecorderPhase::PickingRegion || self.drag_start.is_none() {
            return;
        }
        self.drag_current = Some(event.position);
        let Some((lx, ly, lw, lh)) = self.current_drag_rect() else {
            return;
        };
        self.drag_start = None;
        self.drag_current = None;

        if lw < 16.0 || lh < 16.0 {
            cx.notify();
            return;
        }

        let (disp_id, scale) = {
            let st = self.coord.state.read(cx);
            st.current_display()
                .map(|d| (d.id, d.scale_factor))
                .unwrap_or((0, 1.0))
        };

        let phys_x = (lx * scale).round() as i32;
        let phys_y = (ly * scale).round() as i32;
        let phys_w = align_even_dimension((lw * scale).round() as u32, 64);
        let phys_h = align_even_dimension((lh * scale).round() as u32, 64);

        self.coord.begin_recording(
            CaptureTarget::Region {
                display_id: disp_id,
                x: phys_x,
                y: phys_y,
                width: phys_w,
                height: phys_h,
            },
            cx,
        );
    }
}

impl Render for PickerOverlayView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (phase, scale) = {
            let st = self.coord.state.read(cx);
            let sc = st
                .current_display()
                .map(|d| d.scale_factor)
                .unwrap_or(1.0);
            (st.phase, sc)
        };
        let win_origin = window.bounds().origin;

        let hint_text = if phase == RecorderPhase::PickingWindow {
            "移动鼠标高亮目标窗口，左键单击即锁定跟随录制（Esc 或右键取消）"
        } else {
            "按住左键拖拽框选录制矩形，松开即开始录制（Esc 或右键取消）"
        };

        let highlight_box = if phase == RecorderPhase::PickingWindow {
            self.hovered_window.as_ref().map(|w| {
                let rel_x = w.x as f32 - f32::from(win_origin.x);
                let rel_y = w.y as f32 - f32::from(win_origin.y);
                (
                    rel_x,
                    rel_y,
                    w.width as f32,
                    w.height as f32,
                    format!("{} ({}×{})", w.title, w.width, w.height),
                )
            })
        } else {
            self.current_drag_rect().map(|(x, y, w, h)| {
                let pw = align_even_dimension((w * scale).round() as u32, 64);
                let ph = align_even_dimension((h * scale).round() as u32, 64);
                (x, y, w, h, format!("{pw} × {ph} px"))
            })
        };

        div()
            .id("picker-overlay-root")
            .track_focus(&self.focus_handle)
            .relative()
            .size_full()
            .bg(rgba(0x090B1059))
            .cursor_crosshair()
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, _, cx| {
                if event.keystroke.key == "escape" {
                    this.coord.cancel_picking(cx);
                }
            }))
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(|this, _, _, cx| {
                    this.coord.cancel_picking(cx);
                }),
            )
            .on_mouse_down(MouseButton::Left, cx.listener(Self::handle_left_down))
            .on_mouse_move(cx.listener(Self::handle_mouse_move))
            .on_mouse_up(MouseButton::Left, cx.listener(Self::handle_left_up))
            // 顶部居中操作提示胶囊
            .child(
                div()
                    .flex()
                    .justify_center()
                    .w_full()
                    .pt_8()
                    .child(
                        div()
                            .px_4()
                            .py_2()
                            .rounded_full()
                            .bg(rgba(0x14171CEB))
                            .border_1()
                            .border_color(rgba(0xFFFFFF29))
                            .text_xs()
                            .text_color(rgba(0xF3F4F6FF))
                            .shadow_lg()
                            .child(hint_text),
                    ),
            )
            // 实时高亮框（目标窗口轮廓或用户正在拖拽的自选矩形）
            .when_some(highlight_box, |root, (bx, by, bw, bh, badge)| {
                let _ = point(px(bx), px(by));
                root.child(
                    div()
                        .absolute()
                        .left(px(bx))
                        .top(px(by))
                        .w(px(bw.max(4.0)))
                        .h(px(bh.max(4.0)))
                        .border_2()
                        .border_color(rgba(0xEF4444FF))
                        .bg(rgba(0xEF44441A))
                        .rounded_md()
                        .child(
                            div()
                                .px_2()
                                .py_1()
                                .bg(rgba(0xDC2626F2))
                                .text_xs()
                                .text_color(rgba(0xFFFFFFFF))
                                .rounded_br_md()
                                .child(badge),
                        ),
                )
            })
    }
}
