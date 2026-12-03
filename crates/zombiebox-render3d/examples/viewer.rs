//! Interactive desktop 3D viewer. Run with `cargo run -p zombiebox-render3d --example viewer --features viewer -- [--birch | --fort-defense] [--seed N]`.
use std::{
    collections::HashSet,
    sync::Arc,
    time::{Duration, Instant},
};
use winit::{
    application::ApplicationHandler,
    event::{ElementState, MouseScrollDelta, WindowEvent},
    event_loop::{ActiveEventLoop, ControlFlow, EventLoop},
    keyboard::{KeyCode, PhysicalKey},
    window::{Window, WindowId},
};
use zombiebox_core::{
    ActionGame, ActionInput, ActionOutcome, CountyFixture, FortDialogue, InteractPrompt,
    MotorcycleInput, RideInput, Tile3D, Vec2, Weapon, World, readable_text,
};
use zombiebox_render3d::{CameraMode, GpuContext, Presentation, SurfaceFrameOutcome};

const TICK: Duration = Duration::from_nanos(1_000_000_000 / 60);
const HELP: &str = "WASD move · arrows look · left mouse drag to look/orbit, hold to fire · Space jump · E interact · Z/X/C/V/B/T weapons · R reload · H heal · Shift walk · P pause · 1–5 cameras · wheel zoom · B Birch · N county · F fort defense · Esc quit\nMotorcycle: W throttle · S brake/reverse · A/D steer · left/right arrows lean · E dismount";

#[derive(Clone, Copy)]
enum ViewerMode {
    County,
    Birch,
    FortDefense,
}

#[derive(Clone, Copy)]
enum CountyScene {
    Default,
    ResidentialStreet,
    ColonialLot,
    SplitLevelLot,
    DuplexLot,
    GroceryLot,
    GasStationLot,
    SupportLot,
}

fn county_game(seed: u64, scene: CountyScene) -> Result<ActionGame, String> {
    let fixture = match scene {
        CountyScene::Default | CountyScene::ResidentialStreet => {
            return Ok(ActionGame::county(seed));
        }
        CountyScene::ColonialLot => CountyFixture::ColonialLot,
        CountyScene::SplitLevelLot => CountyFixture::SplitLevelLot,
        CountyScene::DuplexLot => CountyFixture::DuplexLot,
        CountyScene::GroceryLot => CountyFixture::GroceryLot,
        CountyScene::GasStationLot => CountyFixture::GasStationLot,
        CountyScene::SupportLot => CountyFixture::SupportLot,
    };
    let world = World::with_fixture(seed, fixture);
    let plan = world
        .fixture_plan()
        .ok_or("no compatible fixture lot for this seed")?;
    let target = plan.frontage.access;
    let mut game = ActionGame::county_with_world(world);
    game.teleport(Tile3D::from_pos(target, 0))
        .ok_or("fixture access is not a valid teleport destination")?;
    Ok(game)
}

struct View {
    window: Arc<Window>,
    surface: wgpu::Surface<'static>,
    config: wgpu::SurfaceConfiguration,
    gpu: GpuContext,
    presentation: Presentation,
}
struct App {
    view: Option<View>,
    game: ActionGame,
    seed: u64,
    county_scene: CountyScene,
    mode: ViewerMode,
    keys: HashSet<KeyCode>,
    once: HashSet<KeyCode>,
    paused: bool,
    mouse_down: bool,
    mouse_look_delta: Vec2,
    cursor: Option<(f64, f64)>,
    last: Instant,
    accumulator: Duration,
    title_at: Instant,
    frames: u32,
}
impl App {
    fn build_game(
        seed: u64,
        mode: ViewerMode,
        county_scene: CountyScene,
    ) -> Result<ActionGame, String> {
        match mode {
            ViewerMode::Birch => Ok(ActionGame::residential(seed)),
            ViewerMode::FortDefense => ActionGame::fort_defense(seed).map_err(str::to_owned),
            ViewerMode::County => county_game(seed, county_scene),
        }
    }
    fn new(seed: u64, mode: ViewerMode, county_scene: CountyScene) -> Result<Self, String> {
        let game = Self::build_game(seed, mode, county_scene)?;
        Ok(Self {
            view: None,
            game,
            seed,
            county_scene,
            mode,
            keys: HashSet::new(),
            once: HashSet::new(),
            paused: false,
            mouse_down: false,
            mouse_look_delta: Vec2::ZERO,
            cursor: None,
            last: Instant::now(),
            accumulator: Duration::ZERO,
            title_at: Instant::now(),
            frames: 0,
        })
    }
    fn restart(&mut self, mode: ViewerMode) {
        self.game = match Self::build_game(self.seed, mode, self.county_scene) {
            Ok(game) => game,
            Err(error) => {
                eprintln!("Could not restart scenario: {error}");
                return;
            }
        };
        self.mode = mode;
        self.paused = false;
        self.accumulator = Duration::ZERO;
        if let Some(v) = &mut self.view {
            v.presentation.reset();
        }
    }
    fn down(&self, k: KeyCode) -> bool {
        self.keys.contains(&k)
    }
    fn tick(&mut self) {
        let axis = |neg, pos| f32::from(self.down(pos)) - f32::from(self.down(neg));
        let movement_stick = Vec2::new(
            axis(KeyCode::KeyA, KeyCode::KeyD),
            axis(KeyCode::KeyW, KeyCode::KeyS),
        );
        let look_stick = Vec2::new(
            axis(KeyCode::ArrowLeft, KeyCode::ArrowRight),
            axis(KeyCode::ArrowUp, KeyCode::ArrowDown),
        );
        let look_camera = self.view.as_ref().and_then(|v| {
            let camera = v.presentation.camera();
            matches!(camera.mode(), CameraMode::Chase | CameraMode::FirstPerson)
                .then(|| (camera.direct_aim_origin_offset(), camera.sim_pitch_limits()))
        });
        let look_mode = look_camera.is_some();
        let movement = if look_mode {
            movement_stick
        } else {
            let Some(v) = &mut self.view else { return };
            v.presentation
                .camera()
                .current_frame()
                .map_stick_to_world(movement_stick)
        };
        let look = look_camera.map(|(aim_origin_offset, pitch_limits)| zombiebox_core::LookInput {
            delta: Vec2::new(
                self.mouse_look_delta.x * 0.005,
                -self.mouse_look_delta.y * 0.005,
            ),
            stick: Vec2::new(look_stick.x, -look_stick.y),
            aim_origin_offset: Some(aim_origin_offset),
            pitch_limits: Some(pitch_limits),
        });
        self.mouse_look_delta = Vec2::ZERO;
        let aim = if look_mode {
            None
        } else {
            let Some(v) = &mut self.view else { return };
            Some(
                v.presentation
                    .camera()
                    .current_frame()
                    .map_stick_to_world(look_stick),
            )
        };
        let selected = [
            (KeyCode::KeyZ, Weapon::Axe),
            (KeyCode::KeyX, Weapon::Pistol),
            (KeyCode::KeyC, Weapon::Shotgun),
            (KeyCode::KeyV, Weapon::RocketLauncher),
            (KeyCode::KeyB, Weapon::Flamethrower),
            (KeyCode::KeyT, Weapon::AssaultRifle),
        ]
        .into_iter()
        .find_map(|(k, w)| self.once.contains(&k).then_some(w));
        let input = ActionInput {
            movement,
            look,
            jump: self.down(KeyCode::Space),
            aim,
            fire: self.mouse_down,
            interact: self.once.contains(&KeyCode::KeyE),
            select_weapon: selected,
            reload: self.once.contains(&KeyCode::KeyR),
            use_medkit: self.once.contains(&KeyCode::KeyH),
            quiet_walk: self.down(KeyCode::ShiftLeft) || self.down(KeyCode::ShiftRight),
            ride: self.game.mounted_vehicle().map(|_| {
                RideInput::Motorcycle(MotorcycleInput {
                    steer: movement_stick.x,
                    throttle: f32::from(self.down(KeyCode::KeyW)),
                    brake: f32::from(self.down(KeyCode::KeyS)),
                    lean: look_stick.x * 0.6,
                })
            }),
            ..Default::default()
        };
        self.game.step(input);
        let fort_message = match self.game.fort_dialogue() {
            FortDialogue::Offer => {
                Some("Scavenger: The infected are coming. Help us hold the fort? [Y/N]")
            }
            FortDialogue::Thanks => {
                Some("Scavenger: We held the fort. Thanks for fighting alongside us. [Enter]")
            }
            FortDialogue::Lost => Some("Fort overrun. The compound is gone. [Enter]"),
            FortDialogue::None => None,
        };
        if let Some(message) = fort_message {
            println!("{message}");
            if let Some(v) = &self.view {
                v.window.set_title(message);
            }
            self.keys.clear();
            self.mouse_down = false;
            self.mouse_look_delta = Vec2::ZERO;
        }
        if input.interact
            && let Some((_, title, body)) = readable_text(self.game.hud().read_id)
        {
            println!("{title}\n{body}");
        }
        self.once.clear();
        if let Some(v) = &mut self.view {
            v.presentation.observe_tick(&self.game);
        }
    }
    fn redraw(&mut self, event_loop: &ActiveEventLoop) {
        let now = Instant::now();
        let elapsed = now
            .duration_since(self.last)
            .min(Duration::from_millis(250));
        self.last = now;
        if !self.paused && self.game.fort_dialogue() == FortDialogue::None {
            self.accumulator = (self.accumulator + elapsed).min(TICK * 8);
            while self.accumulator >= TICK && self.game.fort_dialogue() == FortDialogue::None {
                self.tick();
                self.accumulator -= TICK;
            }
        } else {
            self.accumulator = Duration::ZERO;
            self.once.clear();
        }
        let Some(v) = &mut self.view else { return };
        let size = v.window.inner_size();
        if size.width == 0 || size.height == 0 {
            return;
        }
        match v.presentation.render_to_surface(
            &v.gpu,
            &v.surface,
            &v.config,
            &self.game,
            elapsed.as_secs_f32(),
        ) {
            Ok(SurfaceFrameOutcome::NeedsReconfigure | SurfaceFrameOutcome::SurfaceLost) => {
                v.surface.configure(&v.gpu.device, &v.config)
            }
            Ok(_) => {}
            Err(e) => {
                eprintln!("render error: {e}");
                event_loop.exit();
                return;
            }
        }
        self.frames += 1;
        if self.game.fort_dialogue() == FortDialogue::None
            && now.duration_since(self.title_at) >= Duration::from_secs(1)
        {
            let h = self.game.hud();
            let s = v.presentation.last_frame_stats();
            let fps = self.frames as f64 / now.duration_since(self.title_at).as_secs_f64();
            let scene = match self.mode {
                ViewerMode::Birch => "Birch",
                ViewerMode::FortDefense => "Fort Defense",
                ViewerMode::County => "County",
            };
            let siege = self.game.siege_hud().map_or_else(String::new, |s| {
                if s.active_wave {
                    format!(
                        " | Wave {}/{} | Allies {}/{}",
                        s.wave, s.total_waves, s.defenders_alive, s.defenders_total
                    )
                } else if h.outcome == ActionOutcome::Won {
                    format!(
                        " | VICTORY ({}/{}) | Allies {}/{}",
                        s.wave, s.total_waves, s.defenders_alive, s.defenders_total
                    )
                } else {
                    format!(
                        " | Prep W{}/{} ({}s) | Allies {}/{}",
                        s.wave,
                        s.total_waves,
                        s.breather_secs,
                        s.defenders_alive,
                        s.defenders_total
                    )
                }
            });
            let mode = v.presentation.camera().mode();
            let paused = if self.paused { " PAUSED" } else { "" };
            let action = match h.mounted {
                Some(bike) => format!(
                    "{:.1} mph · bike {}%",
                    f32::from(bike.speed_mph_x10) / 10.0,
                    bike.condition_pct
                ),
                None => format!(
                    "{:?} {}/{} +{}",
                    h.equipped, h.active_mag, h.active_mag_cap, h.active_reserve
                ),
            };
            let prompt = if h.interact_prompt == InteractPrompt::None {
                String::new()
            } else {
                format!(" | E {:?}", h.interact_prompt)
            };
            v.window.set_title(&format!(
                "Zombiebox {scene} seed {}{siege} | {mode:?}{paused} | HP {}/{} | {action} | medkits {} | infected {} | caches {}/{}{prompt} | {fps:.0} FPS | chunks {}/{} | {} triangles",
                self.seed, h.health, h.max_health, h.medkits, h.zombie_count, h.caches_found,
                h.caches_total, s.chunks_drawn, s.chunks_resident, s.triangles_submitted,
            ));
            self.title_at = now;
            self.frames = 0;
        }
        v.window.request_redraw();
    }
}
impl ApplicationHandler for App {
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        if self.view.is_some() {
            return;
        }
        let window = Arc::new(
            event_loop
                .create_window(
                    Window::default_attributes()
                        .with_title("Zombiebox 3D")
                        .with_inner_size(winit::dpi::LogicalSize::new(1280, 720)),
                )
                .expect("create window"),
        );
        let instance =
            wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle_from_env());
        let surface = instance
            .create_surface(window.clone())
            .expect("create surface");
        let gpu = pollster::block_on(GpuContext::from_instance_and_surface(
            instance,
            Some(&surface),
        ))
        .expect("GPU context");
        let size = window.inner_size();
        let config = surface
            .get_default_config(&gpu.adapter, size.width.max(1), size.height.max(1))
            .expect("surface configuration");
        surface.configure(&gpu.device, &config);
        let presentation = Presentation::new(&gpu, config.width, config.height);
        let mut presentation = presentation;
        presentation.camera_mut().set_mode(CameraMode::FirstPerson);
        presentation
            .camera_mut()
            .initialize_view_from_heading(self.game.player_body().heading);
        self.view = Some(View {
            window,
            surface,
            config,
            gpu,
            presentation,
        });
        self.last = Instant::now();
        eprintln!("{HELP}");
    }
    fn window_event(&mut self, event_loop: &ActiveEventLoop, _id: WindowId, event: WindowEvent) {
        match event {
            WindowEvent::CloseRequested => event_loop.exit(),
            WindowEvent::Focused(false) => {
                self.keys.clear();
                self.once.clear();
                self.mouse_down = false;
                self.accumulator = Duration::ZERO
            }
            WindowEvent::Resized(size) => {
                if size.width > 0 && size.height > 0 {
                    if let Some(v) = &mut self.view {
                        v.config.width = size.width;
                        v.config.height = size.height;
                        v.surface.configure(&v.gpu.device, &v.config);
                        v.presentation
                            .camera_mut()
                            .set_viewport(size.width, size.height);
                    }
                }
            }
            WindowEvent::KeyboardInput { event, .. } => {
                if let PhysicalKey::Code(k) = event.physical_key {
                    if event.state == ElementState::Released {
                        self.keys.remove(&k);
                    } else if !event.repeat && self.game.fort_dialogue() != FortDialogue::None {
                        let response = match (self.game.fort_dialogue(), k) {
                            (FortDialogue::Offer, KeyCode::KeyY) => Some(true),
                            (_, KeyCode::KeyN | KeyCode::Escape) => Some(false),
                            (FortDialogue::Thanks | FortDialogue::Lost, KeyCode::Enter) => {
                                Some(true)
                            }
                            _ => None,
                        };
                        if let Some(accept) = response {
                            self.game.respond_to_fort_dialogue(accept);
                            self.accumulator = Duration::ZERO;
                        }
                    } else if !event.repeat && self.keys.insert(k) {
                        self.once.insert(k);
                        match k {
                            KeyCode::Escape => event_loop.exit(),
                            KeyCode::KeyP => {
                                self.paused = !self.paused;
                                self.accumulator = Duration::ZERO
                            }
                            KeyCode::KeyB => self.restart(ViewerMode::Birch),
                            KeyCode::KeyN => self.restart(ViewerMode::County),
                            KeyCode::KeyF => self.restart(ViewerMode::FortDefense),
                            KeyCode::Digit1
                            | KeyCode::Digit2
                            | KeyCode::Digit3
                            | KeyCode::Digit4
                            | KeyCode::Digit5 => {
                                let mode = match k {
                                    KeyCode::Digit1 => CameraMode::Isometric,
                                    KeyCode::Digit2 => CameraMode::Overhead,
                                    KeyCode::Digit3 => CameraMode::Orbit,
                                    KeyCode::Digit4 => CameraMode::Chase,
                                    _ => CameraMode::FirstPerson,
                                };
                                let heading = self.game.player_body().heading;
                                if let Some(v) = &mut self.view {
                                    let camera = v.presentation.camera_mut();
                                    camera.set_mode(mode);
                                    if matches!(mode, CameraMode::Chase | CameraMode::FirstPerson) {
                                        camera.initialize_view_from_heading(heading);
                                    }
                                }
                            }
                            _ => {}
                        }
                    }
                }
            }
            WindowEvent::MouseInput {
                state,
                button: winit::event::MouseButton::Left,
                ..
            } => {
                self.mouse_down = state == ElementState::Pressed
                    && self.game.fort_dialogue() == FortDialogue::None;
                self.cursor = None;
            }
            WindowEvent::CursorMoved { position, .. } => {
                if self.mouse_down {
                    if let (Some((x, y)), Some(v)) = (self.cursor, &mut self.view) {
                        let delta = Vec2::new((position.x - x) as f32, (position.y - y) as f32);
                        if matches!(
                            v.presentation.camera().mode(),
                            CameraMode::Chase | CameraMode::FirstPerson
                        ) {
                            self.mouse_look_delta += delta;
                        } else {
                            v.presentation
                                .camera_mut()
                                .orbit_rotate(delta.x * 0.005, delta.y * 0.005);
                        }
                    }
                }
                self.cursor = Some((position.x, position.y));
            }
            WindowEvent::MouseWheel { delta, .. } => {
                let d = match delta {
                    MouseScrollDelta::LineDelta(_, y) => y,
                    MouseScrollDelta::PixelDelta(p) => p.y as f32 / 40.0,
                };
                if let Some(v) = &mut self.view {
                    v.presentation.camera_mut().orbit_zoom_by(-d * 0.5);
                }
            }
            WindowEvent::RedrawRequested => self.redraw(event_loop),
            _ => {}
        }
    }
    fn about_to_wait(&mut self, _: &ActiveEventLoop) {
        if let Some(v) = &self.view {
            v.window.request_redraw();
        }
    }
}
fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut mode = ViewerMode::County;
    let mut seed = 42;
    let mut county_scene = CountyScene::Default;
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--birch" => mode = ViewerMode::Birch,
            "--fort-defense" => mode = ViewerMode::FortDefense,
            "--residential-street" => county_scene = CountyScene::ResidentialStreet,
            "--colonial-lot" => county_scene = CountyScene::ColonialLot,
            "--split-level-lot" => county_scene = CountyScene::SplitLevelLot,
            "--duplex-lot" => county_scene = CountyScene::DuplexLot,
            "--grocery-lot" => county_scene = CountyScene::GroceryLot,
            "--gas-station-lot" => county_scene = CountyScene::GasStationLot,
            "--support-lot" => county_scene = CountyScene::SupportLot,
            "--seed" => seed = args.next().ok_or("--seed requires an integer")?.parse()?,
            "--help" | "-h" => {
                println!(
                    "Usage: viewer [--birch | --fort-defense | --residential-street | --colonial-lot | --split-level-lot | --duplex-lot | --grocery-lot | --gas-station-lot | --support-lot] [--seed N]\n{HELP}"
                );
                return Ok(());
            }
            _ => return Err(format!("unknown argument: {arg}").into()),
        }
    }
    let mut app = App::new(seed, mode, county_scene)?;
    let event_loop = EventLoop::new()?;
    event_loop.set_control_flow(ControlFlow::Poll);
    event_loop.run_app(&mut app)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fixture_scenes_start_at_their_access_points() {
        let start = county_game(42, CountyScene::Default).unwrap().player_tile();
        assert_eq!(
            county_game(42, CountyScene::ResidentialStreet)
                .unwrap()
                .player_tile(),
            start
        );
        for (scene, fixture) in [
            (CountyScene::ColonialLot, CountyFixture::ColonialLot),
            (CountyScene::SplitLevelLot, CountyFixture::SplitLevelLot),
            (CountyScene::DuplexLot, CountyFixture::DuplexLot),
            (CountyScene::GroceryLot, CountyFixture::GroceryLot),
            (CountyScene::GasStationLot, CountyFixture::GasStationLot),
            (CountyScene::SupportLot, CountyFixture::SupportLot),
        ] {
            let world = World::with_fixture(42, fixture);
            let expected = world.fixture_plan().unwrap().frontage.access;
            assert_eq!(
                county_game(42, scene).unwrap().player_tile().pos(),
                expected
            );
        }
    }
}
