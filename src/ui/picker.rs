use crate::config::align_even_dimension;
use crate::state::{CaptureTarget, DesktopWindowInfo, RecorderPhase};
use crate::ui::AppCoordinator;
use gpui::{
    Anchor, Bounds, Context, FocusHandle, KeyDownEvent, MouseButton, MouseDownEvent,
    MouseMoveEvent, MouseUpEvent, Pixels, Point, Window, anchored, div, point, prelude::*, px,
    rgba, size,
};

fn local_window_bounds(
    target: &DesktopWindowInfo,
    origin: Point<Pixels>,
    units_per_point: f32,
) -> Bounds<Pixels> {
    Bounds {
        origin: point(
            px(target.x as f32 / units_per_point) - origin.x,
            px(target.y as f32 / units_per_point) - origin.y,
        ),
        size: size(
            px(target.width as f32 / units_per_point),
            px(target.height as f32 / units_per_point),
        ),
    }
}

fn picker_bounds(target: &DesktopWindowInfo, window: &Window) -> Bounds<Pixels> {
    let units = if cfg!(target_os = "windows") {
        window.scale_factor()
    } else {
        1.0
    };
    local_window_bounds(target, window.bounds().origin, units)
}

fn physical_size(bounds: Bounds<Pixels>, scale: f32) -> (u32, u32) {
    (
        align_even_dimension((f32::from(bounds.size.width) * scale).round() as u32, 64),
        align_even_dimension((f32::from(bounds.size.height) * scale).round() as u32, 64),
    )
}

fn size_badge(bounds: Bounds<Pixels>, text: String, window: &Window) -> impl IntoElement {
    let height = px(26.);
    let gap = px(6.);
    // 优先放在上方，GPUI 会在空间不足时翻到另一侧。上下都放不下时改用左右两侧。
    let badge = if bounds.top() < height + gap
        && window.viewport_size().height - bounds.bottom() < height + gap
    {
        anchored()
            .attach(bounds, Anchor::TopRight)
            .anchor(Anchor::TopLeft)
            .offset(point(gap, px(0.)))
    } else {
        anchored()
            .attach(bounds, Anchor::TopLeft)
            .anchor(Anchor::BottomLeft)
            .offset(point(px(0.), -gap))
    };
    badge.snap_to_window_with_margin(px(8.)).child(
        div()
            .px_2()
            .bg(rgba(0xDC2626F2))
            .text_xs()
            .line_height(height)
            .text_color(rgba(0xFFFFFFFF))
            .rounded_md()
            .truncate()
            .child(text),
    )
}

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

    fn current_drag_rect(&self) -> Option<Bounds<Pixels>> {
        let (a, b) = (self.drag_start?, self.drag_current?);
        Some(Bounds::new(
            a.min(&b).max(&Point::default()),
            size((a.x - b.x).abs(), (a.y - b.y).abs()),
        ))
    }

    fn window_at(
        &self,
        position: Point<Pixels>,
        window: &Window,
        cx: &Context<Self>,
    ) -> Option<DesktopWindowInfo> {
        self.coord
            .state
            .read(cx)
            .candidate_windows
            .iter()
            .find(|target| {
                let bounds = picker_bounds(target, window);
                position.x >= bounds.left()
                    && position.x < bounds.right()
                    && position.y >= bounds.top()
                    && position.y < bounds.bottom()
            })
            .cloned()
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
            let hit = self.window_at(event.position, window, cx);

            if self.hovered_window != hit {
                self.hovered_window = hit;
                cx.notify();
            }
        }
    }

    fn handle_left_down(
        &mut self,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let phase = self.coord.state.read(cx).phase;
        if phase == RecorderPhase::PickingRegion {
            self.drag_start = Some(event.position);
            self.drag_current = Some(event.position);
            cx.notify();
        } else if phase == RecorderPhase::PickingWindow
            && let Some(target_win) = self.window_at(event.position, window, cx)
        {
            let (phys_w, phys_h) =
                physical_size(picker_bounds(&target_win, window), window.scale_factor());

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
        let Some(bounds) = self.current_drag_rect() else {
            return;
        };
        self.drag_start = None;
        self.drag_current = None;

        if bounds.size.width < px(16.) || bounds.size.height < px(16.) {
            cx.notify();
            return;
        }

        let (disp_id, scale) = {
            let st = self.coord.state.read(cx);
            st.current_display()
                .map(|d| (d.id, d.scale_factor))
                .unwrap_or((0, 1.0))
        };

        let phys_x = (f32::from(bounds.left()) * scale).round() as i32;
        let phys_y = (f32::from(bounds.top()) * scale).round() as i32;
        let (phys_w, phys_h) = physical_size(bounds, scale);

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
            let sc = st.current_display().map(|d| d.scale_factor).unwrap_or(1.0);
            (st.phase, sc)
        };

        let hint_text = if phase == RecorderPhase::PickingWindow {
            "移动鼠标高亮目标窗口，左键单击即锁定跟随录制（Esc 或右键取消）"
        } else {
            "按住左键拖拽框选录制矩形，松开即开始录制（Esc 或右键取消）"
        };

        let highlight_box = if phase == RecorderPhase::PickingWindow {
            self.hovered_window.as_ref().map(|w| {
                let bounds = picker_bounds(w, window);
                let (width, height) = physical_size(bounds, window.scale_factor());
                (bounds, format!("{} ({width}×{height})", w.title))
            })
        } else {
            self.current_drag_rect().map(|bounds| {
                let (pw, ph) = physical_size(bounds, scale);
                (bounds, format!("{pw} × {ph} px"))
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
            .when(self.drag_start.is_none(), |root| {
                root.child(
                    div().flex().justify_center().w_full().pt_8().child(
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
            })
            // 实时高亮框（目标窗口轮廓或用户正在拖拽的自选矩形）
            .when_some(highlight_box, |root, (mut bounds, badge)| {
                bounds.size = bounds.size.max(&size(px(4.), px(4.)));
                root.child(
                    div()
                        .absolute()
                        .left(bounds.left())
                        .top(bounds.top())
                        .w(bounds.size.width)
                        .h(bounds.size.height)
                        .border_2()
                        .border_color(rgba(0xEF4444FF))
                        .bg(rgba(0xEF44441A))
                        .rounded_md(),
                )
                .child(size_badge(bounds, badge, window))
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn target() -> DesktopWindowInfo {
        DesktopWindowInfo {
            id: 1,
            title: String::new(),
            app_name: String::new(),
            x: -1800,
            y: -120,
            width: 960,
            height: 540,
        }
    }

    #[test]
    fn scaled_windows_monitor_uses_one_transform_for_highlight_and_canvas() {
        let bounds = local_window_bounds(&target(), point(px(-1280.), px(-160.)), 1.5);
        assert_eq!(bounds.origin, point(px(80.), px(80.)));
        assert_eq!(bounds.size, size(px(640.), px(360.)));
        assert_eq!(physical_size(bounds, 1.5), (960, 540));
    }

    #[test]
    fn retina_window_coordinates_are_already_in_points() {
        let bounds = local_window_bounds(&target(), point(px(-1920.), px(-240.)), 1.);
        assert_eq!(bounds.origin, point(px(120.), px(120.)));
        assert_eq!(physical_size(bounds, 2.), (1920, 1080));
    }
}
