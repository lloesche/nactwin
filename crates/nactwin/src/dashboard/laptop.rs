//! The serial terminal folds down over the keyboard to uncover the footwell. Only the
//! rendering moves. The terminal keeps its rows, scrollback and connection.

use eframe::egui::{self, Color32, Mesh, Painter, Ui, pos2, vec2};

use super::{CONSOLE_FONT, Dashboard, Fit, SerialLink, SpriteKey, art};

// Preview.html crossfades the deck over the final sixth and the lid over the final third.
const DECK_FADE: f32 = 1.0 / 6.0;
const LID_FADE: f32 = 1.0 / 3.0;
// Fraction of the footwell hidden under the column in the pedal integration guide.
const ARM_FADE: f32 = 0.15;

pub(super) struct Fold {
    openness: f32,
    hinge: f32,
    height: f32,
    drop: f32,
}

impl Fold {
    pub(super) fn project(&self, y: f32) -> f32 {
        self.hinge + self.drop + (y - self.hinge) * self.height
    }
}

impl Dashboard {
    pub(super) fn laptop_fold(&self, ui: &Ui) -> Fold {
        let lid = &self.art.lid;
        let id = ui.scope_id().with("laptop");
        let openness = ui.ctx().animate_bool_with_time_and_easing(
            id,
            !self.laptop_closed,
            lid.duration_ms / 1000.0,
            |t| t * t * (3.0 - 2.0 * t),
        );
        let h = (openness * std::f32::consts::FRAC_PI_2).sin();
        let drop = lid.drop * (1.0 - h);
        Fold { openness, height: h, drop, hinge: lid.hinge_y }
    }

    pub(super) fn show_laptop(
        &mut self,
        ui: &mut Ui,
        fit: &Fit,
        console: Option<&SerialLink>,
        fold: Fold,
    ) {
        self.draw_laptop(ui, fit, console, &fold);
        // Register the bezel last because its hit area overlaps the top of the terminal.
        let lid = &self.art.lid;
        if fold.openness == 1.0 || fold.openness == 0.0 {
            let hit = art::rect(if self.laptop_closed { lid.open_hit } else { lid.close_hit });
            let button =
                ui.interact(fit.rect(hit), ui.scope_id().with("bezel"), egui::Sense::click());
            if button.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                self.laptop_closed = !self.laptop_closed;
                ui.ctx().request_repaint();
            }
        }
    }

    fn draw_laptop(&mut self, ui: &mut Ui, fit: &Fit, console: Option<&SerialLink>, fold: &Fold) {
        let Fold { openness, drop, .. } = *fold;
        let art = self.art;
        let lid = &art.lid;
        let painter = ui.painter_at(fit.bounds());
        if openness < 1.0 {
            self.draw_pedals(&painter, fit);
        }
        let deck = (openness / DECK_FADE).min(1.0);
        if deck < 1.0 {
            let mut edge = painter.clone();
            edge.multiply_opacity(1.0 - deck);
            self.sprites.draw(&edge, fit, SpriteKey::Layer("laptop-closed"), || {
                art.layer("laptop-closed").iter().collect()
            });
        }
        if openness == 0.0 {
            return;
        }

        self.draw_lid(ui, fit, console, fold, &painter);
        let laptop = art.layer("laptop");
        let key = SpriteKey::LayerSlice("laptop", lid.deck_start, laptop.len());
        let mut base = painter;
        base.multiply_opacity(deck);
        self.sprites.draw_offset(&base, fit, key, vec2(0.0, drop), || {
            laptop[lid.deck_start..].iter().collect()
        });
    }

    /// The screen and text move together without resizing the UART grid. The keyboard
    /// covers the lower edge of the frame throughout the motion.
    fn draw_lid(
        &mut self,
        ui: &mut Ui,
        fit: &Fit,
        console: Option<&SerialLink>,
        fold: &Fold,
        painter: &Painter,
    ) {
        let art = self.art;
        let Fold { openness, height: h, drop, .. } = *fold;
        let frame = &art.layer("laptop")[..art.lid.deck_start];
        let ctx = ui.ctx();
        let layer = egui::LayerId::new(egui::Order::Background, ui.scope_id().with("moving lid"));
        let mut screen = if openness == 1.0 {
            painter.clone()
        } else {
            Painter::new(ctx.clone(), layer, fit.bounds())
        };
        screen.multiply_opacity((openness / LID_FADE).min(1.0));
        self.sprites.draw(&screen, fit, SpriteKey::LaptopScreen, || {
            frame.iter().chain(art.layer("uart-console")).collect()
        });
        let area = fit.rect(art.console);
        let font = CONSOLE_FONT * fit.scale();
        if openness == 1.0 {
            if let Some(link) = console {
                self.console.show(ui, area, link, font);
            }
            return;
        }
        if let Some(link) = console {
            let mut text = screen.with_clip_rect(area);
            text.multiply_opacity(h);
            self.console.preview(&text, link, font);
        }
        let shapes = ctx.graphics_mut(|g| std::mem::take(g.entry(layer)));
        let window =
            Fold { hinge: fit.pos(pos2(0.0, fold.hinge)).y, drop: drop * fit.scale(), ..*fold };
        for primitive in
            ctx.tessellate(shapes.all_entries().cloned().collect(), ctx.pixels_per_point())
        {
            if let egui::epaint::Primitive::Mesh(mut mesh) = primitive.primitive {
                let mut clip = primitive.clip_rect;
                clip.min.y = window.project(clip.min.y);
                clip.max.y = window.project(clip.max.y);
                for vertex in &mut mesh.vertices {
                    vertex.pos.y = window.project(vertex.pos.y);
                }
                painter.with_clip_rect(clip).add(mesh);
            }
        }
    }

    fn draw_pedals(&mut self, painter: &Painter, fit: &Fit) {
        let art = self.art;
        let layers = &["brake", "accelerator"];
        let Some(sprite) =
            self.sprites.sprite(painter, SpriteKey::Group(layers), art.footwell, || {
                layers.iter().flat_map(|id| art.layer(id)).collect()
            })
        else {
            return;
        };
        // The arms disappear into the steering column across the top 15% of the canvas.
        let mut mesh = Mesh::with_texture(sprite.texture.id());
        let fade = art.footwell.height() * ARM_FADE / sprite.area.height();
        for (v, color) in
            [(0.0, Color32::TRANSPARENT), (fade, Color32::WHITE), (1.0, Color32::WHITE)]
        {
            for u in [0.0, 1.0] {
                let uv = pos2(u, v);
                mesh.vertices.push(egui::epaint::Vertex {
                    pos: fit.pos(sprite.area.lerp_inside(uv.to_vec2())),
                    uv,
                    color,
                });
            }
        }
        mesh.indices.extend([0, 1, 2, 1, 3, 2, 2, 3, 4, 3, 5, 4]);
        painter.with_clip_rect(fit.rect(art.footwell)).add(mesh);
    }
}
