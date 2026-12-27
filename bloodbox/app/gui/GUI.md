# From egui to `gui`

How to port UI code from Rust to Blood. One line for each call or pattern the app uses, then ten examples (they compile, and run in a
test). `gui.Ui` was compared with egui 0.33.3 on the same input, frame by frame: same triangles, same clicks, same repaints. So port the
Rust line by line and keep the order of the calls: order decides what is painted on top and who gets a click.

## Five things that are different

1. **One object.** `ui`, `ui.ctx()`, `ui.painter()`, `ctx.input(..)`, `ctx.memory(..)` are all `mut ui: gui.Ui`. A Rust function that takes
   `p: &Painter`, `ctx` and `ui` takes only `mut ui` here, as its first parameter.
2. **Begin and end instead of closures.** Every `begin_x` needs its `end_x` on every way out: no `return` or `?` in between. If a Rust
   closure returns early, put its body in a function of its own. `ui.unbalanced` counts mistakes; tests assert that it is 0.
3. **Clip and opacity are fields of `ui`, not of a painter.** A Rust `let p = ui.painter().clone();` *before* `ui.disable()`,
   `ui.set_opacity(..)` or `ui.set_clip_rect(..)` keeps the old values. Here everything after the change is affected, so remember the
   old value (`let solid = ui.fade`) and put it back for what `p` painted.
4. **A `Response` is plain data** with fields: `resp.hovered`, not `resp.hovered()`. It is `Copy`.
5. **A `Galley` has its colours in it.** Rust's `p.galley(at, g, color)` uses `color` only for text laid out without one, which the app never
   does, so it is dropped: `ui.galley(at, g)`. Also when that `color` is a faded one: it has no effect in Rust.

## Shapes: `ui.painter()`

| Rust | Blood |
|---|---|
| `p.line_segment([a, b], Stroke::new(w, c))` | `ui.segment(a, b, gui.stroke(w, c))` |
| `Shape::line(points, s)` | `ui.line(points, s)` |
| `Shape::closed_line(points, s)` | `ui.closed_line(points, s)` |
| `Shape::convex_polygon(points, fill, s)` | `ui.polygon(points, fill, s)` |
| `Shape::dashed_line(&points, s, dash, gap)` | `ui.dashed_line(points, s, dash, gap)` |
| `PathShape { closed: false, stroke: PathStroke::new_uv(w, f), .. }` | `ui.shaded_line(points, w) { p => colour }` |
| the same, `closed: true` | `ui.shaded_loop(points, w) { p => colour }` |
| `PathShape` with `PathStroke::new(w, c)` | `ui.line` or `ui.closed_line` |
| `p.circle_filled(c, r, fill)` | `ui.disc(c, r, fill)` |
| `p.circle_stroke(c, r, s)` | `ui.ring(c, r, s)` |
| `p.circle(c, r, fill, s)` | `ui.circle(c, r, fill, s)` |
| `p.rect_filled(r, radius, fill)` | `ui.rect(r, radius, fill)` |
| `p.rect_stroke(r, radius, s, StrokeKind::Inside)` | `ui.rect_stroke(r, radius, s, .Inside)` |
| `p.rect(r, radius, fill, s, kind)` | `ui.rectangle(r, gui.RectStyle { radius, fill, stroke: s, kind })` |
| `RectShape::filled(r, radius, c).with_blur_width(b)` | `ui.rect_blurred(r, radius, c, b)` |
| `Mesh::default()`, `colored_vertex(p, c)`, `add_triangle(a, b, c)`, `p.add(Shape::mesh(m))` | `ui.begin_mesh()`, `ui.vertex(p, c)`, `ui.triangle(a, b, c)`, `ui.end_mesh()`: numbers count from 0 again after each `begin_mesh`; paint nothing else in between |
| `ctx.load_texture(name, ColorImage::from_rgba_unmultiplied(..), LINEAR)` | `ui.load_picture(w, h, move rgba) -> gui.TextureId`, once, not every frame. `rgba` must be premultiplied: `gui.rgba(r, g, b, a)` does it as `ecolor` does |
| `p.image(tex.id(), r, uv, Color32::WHITE)` | `ui.picture(r, tex, gui.ltrb(0.0, 0.0, 1.0, 1.0), gui.WHITE)` |
| `Vec<Pos2>` built every frame for a line | `let v = ui.take_points()`, fill it, use it, `ui.give_points(move v)`: no allocation. Not nested |
| `p.with_clip_rect(r)`, `ui.painter_at(r)` | `let old = ui.clip; ui.clip = r.intersect(old)` … `ui.clip = old`: both intersect with the clip there is |
| `ui.set_clip_rect(r)`, `ui.clip_rect()` | `ui.clip = r`, `ui.clip` (the end of the region puts it back) |
| `ui.set_opacity(k)`, `ui.multiply_opacity(k)`, `ui.opacity()` | the same; `ui.fade` |
| `ctx.layer_painter(LayerId::new(Order::Tooltip, id))` | `ui.begin_layer(.Tooltip, id)` … `ui.end_layer()` (example 9). Only to measure text: no layer needed |
| `ui.is_rect_visible(r)` | `ui.is_visible(r)` |
| `ctx.graphics(\|g\| g.get(layer).is_some_and(..))` | `ui.paints_on(order, id)` |

## Colours, geometry

| Rust | Blood |
|---|---|
| `Color32::from_rgb(r, g, b)`, `from_rgba_unmultiplied(r, g, b, a)`, `from_rgba_premultiplied` | `gui.rgb`, `gui.rgba`, `gui.premul` |
| `Color32::WHITE`, `TRANSPARENT`, `from_black_alpha(a)` | `gui.WHITE`, `gui.CLEAR`, `gui.black(a)` |
| `c.gamma_multiply(k)` | `c.faded(k)` |
| `Stroke::new(w, c)`, `Stroke::NONE` | `gui.stroke(w, c)`, `gui.NO_STROKE` |
| `pos2(x, y)`, `vec2(x, y)`, `Vec2::angled(a)`, `Vec2::splat(v)` | `gui.pos2`, `gui.vec2`, `gui.angled(a)`, `gui.vec2(v, v)` |
| `p + vec2(x, y)`, `p + v`, `p - v`, `a - b` (points) | `p.add(x, y)`, `p.plus(v)`, `p.minus(v)`, `a.sub(b)` |
| `v * k`, `v / k`, `-v` | `v.times(k)`, `v.over(k)`, `v.neg()` |
| `Rect::from_min_max(a, b)`, `from_min_size(p, vec2(w, h))`, `from_center_size(c, vec2(w, h))` | `gui.rect(a, b)` or `gui.ltrb(l, t, r, b)`, `gui.rect_at(p, w, h)`, `gui.rect_around(c, w, h)` |
| `r.left()`, `r.center()`, `r.right_top()`, `r.width()`, `r.contains(p)`, `r.expand(k)`, `r.shrink(k)`, `r.intersect(o)`, `r.union(o)` … | the same names |
| `r.expand2(vec2(x, y))`, `r.shrink2(..)`, `r.translate(vec2(x, y))` | `r.expand2(x, y)`, `r.shrink2(x, y)`, `r.translate(x, y)` |
| `r.size()`, `Rect::NOTHING`, `Rect::EVERYTHING` | `r.size()`, `gui.NOTHING`, `gui.EVERYTHING` |
| `lerp(a..=b, t)`, `remap_clamp(x, a..=b, c..=d)` | `gui.lerp(a, b, t)`, `gui.remap_clamp(x, a, b, c, d)` |
| `Align2::LEFT_TOP`, `LEFT_CENTER`, `CENTER_CENTER`, `RIGHT_CENTER`, `CENTER_TOP` … | `.LeftTop`, `.LeftCenter`, `.Center`, `.RightCenter`, `.CenterTop` … |
| `x as u8` for a float (cuts off, stays in range) | `x.to_u8()` |

## Text

| Rust | Blood |
|---|---|
| `glass::font(s)`, `font_sb(s)`, `FontId::monospace(s)` | `gui.font(s)`, `gui.font_sb(s)`, `gui.mono(s)` |
| `p.text(at, anchor, s, font, color)` | `ui.text(at, anchor, s, font, color) -> Rect` |
| `p.layout_no_wrap(s, font, color)` | `ui.line_of(s, font, color) -> gui.Galley` |
| `g.size()`, `g.elided`, `g.rows.len()` | `g.size()`, `g.elided`, `g.rows` |
| `p.galley(at, g, _)` | `ui.galley(at, g)` |
| `galley_with_override_text_color(at, g, c)` | `ui.galley_tinted(at, g, .Some(c))` |
| `LayoutJob::single_section(s, fmt)`; `job.append(s, 0.0, fmt)` | `gui.job(s, font, color)`; `j.append(s, font, color)` |
| `TextFormat { extra_letter_spacing, .. }`, leading space | `Section.letter_spacing`, `Section.leading_space` in `j.sections`; for one line `ui.spaced(s, font, color, spacing)` |
| `TextWrapping::truncate_at_width(w)` | `ui.line_within(s, w, font, color)`, or `j.truncated(w)` |
| `TextWrapping { max_width, max_rows, .. }` with one style | `ui.rows_within(s, w, rows, font, color)` |
| the same with several styles | `j.max_width`, `j.max_rows`, `j.break_anywhere`, `j.ellipsis`, `j.halign` |
| `p.layout_job(job)` | `ui.layout(j)` |
| keeping a galley in the page's state | don't: a `Galley` is good until the end of the frame. Laying out the same text again costs a lookup |

## Widgets, regions

| Rust | Blood |
|---|---|
| `Id::new("x")`, `id.with("y")`, `id.with(i)`, `Id::new(("x", i))` | `gui.id("x")`, `id.with("y")`, `id.with_n(i)`, `gui.id("x").with_n(i)` |
| `ui.interact(r, id, Sense::click())` | `ui.interact(r, id, .Click)` |
| `Sense::hover()`, `click()`, `drag()`, `click_and_drag()` | `.Hover`, `.Click`, `.Drag`, `.ClickDrag` |
| `ui.allocate_exact_size(vec2(w, h), sense)` | `ui.allocate(w, h, sense) -> (Rect, Response)` |
| `ui.allocate_rect(r, sense)` | `ui.allocate_rect(r, sense)` |
| `ui.add_space(h)`, `ui.available_width()`, `ui.max_rect()`, `ui.min_rect()`, `ui.set_height(h)`, `ui.set_max_width(w)`, `ui.id()` | the same |
| `ui.available_rect_before_wrap()`, `ui.cursor()` | `ui.available()`, `ui.cursor_rect()` |
| `ui.expand_to_include_rect(r)` | `ui.expand_to(r)` |
| `ui.spacing_mut().item_spacing = vec2(x, y)`, `.item_spacing.y = 0.0` | `ui.spacing = gui.vec2(x, y)`, `ui.spacing.y = 0.0` (the end of the region puts it back) |
| `ui.scope_builder(UiBuilder::new().max_rect(r), \|ui\| ..)` | `ui.begin_scope(r)` … `ui.end_scope()` |
| `ui.scope(\|ui\| ..)` | `ui.begin_scope(ui.available())` … `ui.end_scope()` |
| `let mut c = ui.new_child(UiBuilder::new().max_rect(r))` | `ui.begin_region(r)` … `ui.end_region()`: takes no space in `ui` |
| `ui.disable()`, `ui.is_enabled()` | the same. Things that are off are half as opaque |
| `ui.rect_contains_pointer(r)` | `ui.contains_pointer(r)` |
| `CentralPanel::default().frame(Frame::NONE).show(ctx, ..)` | nothing: between `begin_frame` and `end_frame` you are in it. `ui.max_rect()` is the window |

## What the user did: `Response`

| Rust | Blood |
|---|---|
| `resp.hovered()`, `contains_pointer()`, `clicked()`, `double_clicked()`, `triple_clicked()`, `secondary_clicked()`, `dragged()`, `drag_started()`, `drag_stopped()`, `changed()` | the same names as fields |
| `resp.clicked_by(PointerButton::Primary)` | `resp.clicked_by_mouse` (`clicked` is also true for Space and Enter) |
| `resp.is_pointer_button_down_on()` | `resp.down` |
| `resp.hover_pos()`, `resp.interact_pointer_pos()` | `resp.hover_pos`, `resp.pos` |
| `resp.drag_delta()` | `ui.pointer.delta` while `resp.dragged` |
| `resp.has_focus()` | `ui.focused && ui.has_focus(resp.id)` (egui wants the window in front, too) |
| `resp.lost_focus()`, `gained_focus()`, `request_focus()`, `surrender_focus()` | `ui.lost_focus(id)`, `ui.gained_focus(id)`, `ui.request_focus(id)`, `ui.surrender_focus(id)` |
| `resp.on_hover_text(s)` | `ui.hover_text(resp, s)`. Build a long `s` only `if resp.hovered` |
| `resp.on_hover_cursor(c)` | `if resp.hovered { ui.set_cursor(c) }` |
| `ctx.set_cursor_icon(CursorIcon::PointingHand)` | `ui.set_cursor(.PointingHand)` (the last one in a frame wins) |
| `resp.rect`, `resp.id`, `resp.sense`, `resp.layer_id` | `rect`, `id`, `sense`, `layer` |
| `ctx.read_response(id)` | `ui.response_of(id) -> Option<Response>` |

## Input: `ctx.input(|i| ..)`

| Rust | Blood |
|---|---|
| `i.time`, `i.stable_dt`, `i.predicted_dt` | `ui.time`, `ui.dt`, `ui.frame_dt` |
| `i.pointer.hover_pos()`, `ctx.pointer_hover_pos()`, `pointer_latest_pos()` | `ui.pointer.pos` |
| `i.pointer.interact_pos()` | `ui.pointer.interact_pos` |
| `i.pointer.delta()`, `velocity()`, `press_origin()` | `ui.pointer.delta`, `.velocity`, `.press_origin` |
| `i.pointer.primary_down()`, `any_down()`, `any_pressed()`, `any_released()`, `any_click()` | the same on `ui.pointer` |
| `i.pointer.button_pressed(PointerButton::Extra1)`, `button_down(b)` | `ui.pointer.pressed(.Extra1)`, `ui.pointer.button_down(b)` |
| `i.raw_scroll_delta`, `i.smooth_scroll_delta` | `ui.raw_scroll`, `ui.scroll` |
| `i.modifiers.command`, `.ctrl`, `.shift`, `.alt` | `ui.mods.ctrl`, `.ctrl`, `.shift`, `.alt` |
| `i.key_pressed(Key::ArrowDown)`, `i.key_down(k)` | `ui.key_pressed(.ArrowDown)`, `ui.key_down(k)` |
| `Key::C`, `Key::Num0`, `Key::F2` | `.Char('C')`, `.Char('0')`, `.F(2)` |
| `i.consume_key(Modifiers::NONE, Key::Escape)` | `ui.consume_key(gui.Mods {}, .Escape)` |
| `i.events` | `ui.events` (`gui.Event`) |
| `i.focused`, `i.viewport().minimized`, `.maximized` | `ui.focused`, `ui.minimized`, `ui.maximized` |
| `i.content_rect()`, `ctx.content_rect()`, `ctx.viewport_rect()` | `ui.screen` |
| `ctx.pixels_per_point()` | `ui.ppp` |
| `ctx.cumulative_pass_nr()` | `ui.frame_nr` |

## Memory and animation

| Rust | Blood |
|---|---|
| `ctx.animate_bool_with_time(id, on, secs)` | `ui.animate_bool(id, on, secs)` |
| `ctx.animate_value_with_time(id, v, secs)` | `ui.animate_value(id, v, secs)` |
| `glass::spring(ctx, id, target)` | `glass.spring(mut ui, id, target) -> (x, v)` |
| forgetting a spring (`d.remove::<(f32, f32)>(id)`) | `glass.forget_spring(mut ui, id)` |
| `d.insert_temp(id, (x, 0.0f32))` to start a spring somewhere | `ui.keep_pair(id, x, 0.0)` |
| `ctx.data(\|d\| d.get_temp::<f64>(id))`, `insert_temp`, `remove` | `ui.kept(id) -> Option<f64>`, `ui.keep(id, v)`, `ui.forget(id)` (example 10) |
| anything larger in `data` | a field of the page's state |
| `m.has_focus(id)`, `m.focused()`, `m.request_focus(id)`, `m.surrender_focus(id)` | `ui.has_focus(id)`, `ui.focused_id()`, `ui.request_focus(id)`, `ui.surrender_focus(id)` |
| `m.had_focus_last_frame(id)` | `ui.had_focus(id)` |
| `ctx.wants_keyboard_input()` | `ui.wants_keyboard()` |
| `ctx.request_repaint()`, `request_repaint_after(Duration)` from UI code | `ui.request_repaint()`, `ui.request_repaint_after(secs)` |
| `ctx.request_repaint()` from a worker thread | the platform's `Waker` (`ui` never leaves the UI thread) |
| `ctx.options_mut(\|o\| o.max_passes = ..)`, `ctx.all_styles_mut(..)`, `ctx.set_fonts(..)` | nothing: the app's style and fonts are built in |

## Areas, scrolling, text fields, the window

| Rust | Blood |
|---|---|
| `Area::new(id).order(Order::Foreground).fixed_pos(at).show(ctx, \|ui\| ..)` | `ui.begin_area(id, .Foreground, at)` … `ui.end_area() -> Rect` (example 4). The first frame only measures; then it fades in, as in egui |
| `.constrain(false)`, `.pivot(a)`, `.interactable(false)`, `.sense(s)`, `.default_width(w)` | labels: `constrain: false`, `pivot: a`, `sense: .Hover`, `sense: s`, `width: w` |
| `ctx.move_to_top(LayerId::new(order, id))` | `ui.move_to_top(order, id)` |
| `ScrollArea::vertical().id_salt("x").auto_shrink([false, false]).show(ui, \|ui\| ..)` | `ui.begin_scroll(ui.id().with("x"))` … `ui.end_scroll()`. It never shrinks. Without `id_salt`: any `id` of its own |
| `.show_rows(ui, row_h, n, \|ui, range\| ..)` | `let (from, to) = ui.begin_scroll_rows(id, row_h, n)` … `ui.end_scroll()` (example 1) |
| `area = area.vertical_scroll_offset(y)` in an `if` | `offset: to` with `to: Option<f32>`, `.None` when it doesn't scroll by itself |
| `out.state.offset.y`, `out.inner_rect`, `out.content_size.y`, `out.id` | `offset`, `inside`, `content.y`, `id` of what `end_scroll` returns |
| `scroll_area::State::load(ctx, id)` | `ui.scroll_offset(id) -> Option<f32>` |
| `ui.scroll_to_rect(r, Some(Align::Center))`, `Align::TOP`, `None` | `ui.scroll_to_rect(r, .Some(.Center))`, `.Some(.Min)`, `.None` |
| `ui.put(te, TextEdit::singleline(&mut s).id(id).font(f).hint_text(h) ..)` | `ui.text_field(te, id, mut s, h, gui.FieldStyle { .. })` (example 5) |
| `TextEditState::load` … `set_char_range(0..n)` … `store` | `ui.select_all(id, s)` |
| `ctx.copy_text(s)` | `ui.copy_text(s)` |
| `ViewportCommand::Close`, `Minimized(true)`, `Maximized(b)`, `StartDrag`, `BeginResize(d)` | `ui.command(.Close)`, `.Minimize`, `.Maximize(b)`, `.StartDrag`, `.StartResize(edge)` |
| `ViewportCommand::Screenshot(data)` | `ui.request_screenshot(tag)` |

## The glass kit

`glass.rs` is `glass.blood` and `glass_controls.blood`, `netui/widgets.rs` is `netui.widgets`. Same names, `mut ui` first, `id` second.

| Rust | Blood |
|---|---|
| `glass::BLUE` … (`(u8, u8, u8)`) | `glass.BLUE` … are opaque `gui.Color`s |
| `lerp_rgb(a, b, t)` | `glass.lerp_color(a, b, t)` |
| `glow_k()`, `shine_k()`, `set_intensity(g, s)` | `ui.glow`, `ui.shine` |
| `Mat { .. }` with a base from a function | `glass.Mat { fill, tint, .. }`: all fields have defaults, those of a card |
| `segments(r, &w)` (a `Vec<Rect>`) | `glass.segment(r, shares, i) -> Rect` |
| `segmented(ui, id, r, &labels, &mut sel)` | `glass.segmented(mut ui, id, r, labels, mut sel)`, `sel: u64` |
| `slider(ui, id, r, &mut v, a..=b, accent)` | `glass.slider(mut ui, id, r, mut v, a, b, accent)` |
| `pill_button(ui, id, r, label, Tone::Glass, false)` | `glass.pill_button(mut ui, id, r, label, .Glass, false)` |
| `empty_state(p, r, title, Some(d))`, `None` | `netui.widgets.empty_state(mut ui, r, title, d)`, `""` |

## Ten examples

`Look` is the page's state:

```blood
struct Look { pub chosen: u64 = 0, pub offset: f32 = 0.0, pub open: bool = false, pub opened_at: f64 = 0.0, pub text: str = "", pub scroll_to: Option<f32> = .None }
```

**1. A scroll area with rows.** Only the rows that show are drawn.

```blood
fn table(mut ui: gui.Ui, body: gui.Rect, names: [str], mut st: Look) {
    ui.begin_scope(body)
    ui.spacing.y = 0.0
    let (from, to) = ui.begin_scroll_rows(gui.id("things"), netui.widgets.ROW_H, names.len(), offset: std.mem.take(mut st.scroll_to))
    for i in from..to { row(mut ui, i, names[i], mut st) }
    let _ = ui.end_scroll()
    let _ = ui.end_scope()
}
```

**2. A row of a table**: hover, click, double click, text that is cut off.

```blood
fn row(mut ui: gui.Ui, i: u64, name: str, mut st: Look) {
    let (r, resp) = ui.allocate(ui.available_width(), netui.widgets.ROW_H, .Click)
    if resp.hovered { netui.widgets.row_hover(mut ui, r); ui.set_cursor(.PointingHand) }
    if resp.clicked { st.chosen = i }
    if resp.double_clicked { st.open = true }
    let g = glass.elided(mut ui, name, r.width() - 24.0, gui.font(13.0), if st.chosen == i { glass.TEXT } else { glass.text2() })
    ui.galley(gui.pos2(r.left() + 12.0, r.center().y - g.size().y / 2.0), g)
}
```

**3. A part of the page with its own clip and opacity.** The end puts clip, opacity and `disable` back.

```blood
fn part(mut ui: gui.Ui, r: gui.Rect, alpha: f32) {
    ui.begin_scope(r)
    ui.clip = r.intersect(ui.clip)
    ui.set_opacity(alpha)
    if alpha < 1.0 { ui.disable() }
    let _ = glass.pill_button(mut ui, gui.id("part-go"), gui.rect_at(r.min, 90.0, 30.0), "Go", .Glass, false)
    let _ = ui.end_scope()
}
```

**4. A popover that fades**, and closes on a click elsewhere or Escape.

```blood
fn popover(mut ui: gui.Ui, button: gui.Rect, mut st: Look) {
    let t = ui.animate_bool(gui.id("pop-t"), st.open, 0.14)
    if t <= 0.0 { return }
    ui.begin_area(gui.id("pop"), .Foreground, gui.pos2(button.right() - 260.0, button.bottom() + 8.0 - 6.0 * (1.0 - t)))
    ui.set_opacity(t)
    let (r, _) = ui.allocate(260.0, 120.0, .Click)
    glass.card(mut ui, r, 18.0)
    let _ = ui.end_area()
    let outside = ui.pointer.any_pressed() && (if ui.pointer.interact_pos is .Some(p) { !r.contains(p) && !button.contains(p) } else { false })
    if outside || ui.consume_key(gui.Mods {}, .Escape) { st.open = false }
}
```

**5. A text field**, with everything selected when it opens.

```blood
fn name_field(mut ui: gui.Ui, r: gui.Rect, mut st: Look, fresh: bool) {
    let id = gui.id("name")
    let resp = ui.text_field(r, id, mut st.text, "Drive name", gui.FieldStyle { font: gui.font_sb(14.5), color: glass.TEXT, hint_color: glass.text3(), limit: 32 })
    if fresh { ui.request_focus(id); ui.select_all(id, st.text); return }
    if ui.lost_focus(id) && ui.key_pressed(.Enter) { st.text = st.text.trim() }
    if resp.changed { st.chosen = 0 }
}
```

**6. A tooltip.**

```blood
fn dot(mut ui: gui.Ui, c: gui.Pos2) {
    let resp = ui.interact(gui.rect_around(c, 16.0, 16.0), gui.id("dot"), .Hover)
    netui.widgets.status_dot(mut ui, c, glass.GREEN, true)
    ui.hover_text(resp, "Answers in 3 ms")
}
```

**7. Animated values.** They ask for the frames they need, and for none when they have arrived.

```blood
fn meter(mut ui: gui.Ui, r: gui.Rect, share: f32) {
    let shown = ui.animate_value(gui.id("meter"), share, 0.35)
    let (x, _) = glass.spring(mut ui, gui.id("knob"), r.left() + r.width() * shown)
    netui.widgets.progress(mut ui, r, shown, glass.BLUE)
    ui.disc(gui.pos2(x, r.center().y), 5.0, gui.WHITE)
}
```

**8. Dragging.**

```blood
fn drag(mut ui: gui.Ui, r: gui.Rect, mut st: Look) {
    let resp = ui.interact(r, gui.id("map"), .ClickDrag)
    if resp.dragged { st.offset += ui.pointer.delta.x; ui.set_cursor(.ResizeHorizontal) }
    if resp.drag_stopped || resp.double_clicked { st.offset = 0.0 }
}
```

**9. Painting on another layer**, here above everything.

```blood
fn bubble(mut ui: gui.Ui, text: str) {
    let .Some(at) = ui.pointer.pos else { return }
    ui.begin_layer(.Tooltip, gui.id("bubble"))
    let g = ui.line_of(text, gui.font(12.5), glass.TEXT)
    let r = gui.rect_at(at.add(14.0, 18.0), g.size().x + 20.0, g.size().y + 12.0)
    ui.rect(r, 9.0, gui.rgba(30, 30, 40, 240))
    ui.galley(r.min.add(10.0, 6.0), g)
    ui.end_layer()
}
```

**10. A value that a widget keeps** from frame to frame.

```blood
fn wave(mut ui: gui.Ui, hovered: bool) -> f32 {
    let key = gui.id("wave")
    if !hovered { ui.forget(key); return 0.0 }
    let start = ui.kept(key) ?? ui.time
    ui.keep(key, start)
    let left = 1.0 - std.f32.clamp((ui.time - start).to_f32() / 0.9, 0.0, 1.0)
    if left > 0.0 { ui.request_repaint() }
    left * left
}
```

## For whoever runs the frames

`begin_frame(mut input)`, draw, `end_frame(mut frame, mut out)`. Before the next `begin_frame`, `take_back(mut frame)` returns the frame's buffers;
without it nothing looks different, but two sets of them are kept.

- `out.repaint_after` is the time until the next frame if nothing happens: 0 = now, infinity = never.
- When a `Waker` causes a frame, `input.woken` is true and the frame gets a second one after it, as with egui's `request_repaint` from another thread.
  (`Window.next` sets it. A program with a window of its own has to: `ui.dt` depends on it too.)
- Ctrl +, - and 0 change `ui.zoom`. The window multiplies it into the screen's scale: `input.ppp = scale * ui.zoom`; positions and
  `input.screen` are pixels divided by that.
- `Key.Char` must also carry `'+'`, `'='` and `'-'`, or zooming with the keyboard doesn't work.

## Tests

`gui/ui/ui_tests.blood` shows how to run a page without a window: `Ui.new()`, an `Input` with events, two frames so that it settles, then
hover before you click. `std.perf.heap_allocs()` before and after some frames must be equal: a page that rests allocates nothing.
