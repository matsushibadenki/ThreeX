#[cfg(target_arch = "wasm32")]
mod browser {
    use std::sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    };
    use wasm_bindgen::prelude::*;
    #[wasm_bindgen]
    pub struct Runtime {
        scene: threex_core::Scene,
        device_lost: Arc<AtomicBool>,
        renderer: threex_renderer::Renderer,
        surface: wgpu::Surface<'static>,
        config: wgpu::SurfaceConfiguration,
        canvas_configuration: Option<(js_sys::Object, js_sys::Function)>,
    }
    #[wasm_bindgen]
    impl Runtime {
        #[wasm_bindgen(js_name=create)]
        pub async fn create(canvas: web_sys::HtmlCanvasElement) -> Result<Runtime, JsValue> {
            let context = canvas.get_context("webgpu")?;
            create_runtime(wgpu::SurfaceTarget::Canvas(canvas), context).await
        }

        pub async fn create_offscreen(
            canvas: web_sys::OffscreenCanvas,
        ) -> Result<Runtime, JsValue> {
            let context = canvas.get_context("webgpu")?;
            create_runtime(wgpu::SurfaceTarget::OffscreenCanvas(canvas), context).await
        }

        #[wasm_bindgen(getter)]
        pub fn device_lost(&self) -> bool {
            self.device_lost.load(Ordering::Relaxed)
        }

        pub fn set_particle_emitter(
            &mut self,
            count: u32,
            origin: &[f32],
            lifetime: f32,
            radius: f32,
            color: &[f32],
        ) -> Result<(), JsValue> {
            let emitter = if count == 0 {
                None
            } else {
                Some(threex_renderer::particles::ParticleEmitter {
                    count,
                    lifetime,
                    radius,
                    origin: origin
                        .try_into()
                        .map_err(|_| JsValue::from_str("Expected particle origin"))?,
                    color: color
                        .try_into()
                        .map_err(|_| JsValue::from_str("Expected particle color"))?,
                })
            };
            self.renderer
                .set_particle_emitter(emitter)
                .map_err(JsValue::from_str)
        }

        pub fn set_particle_time(&mut self, seconds: f64) -> Result<(), JsValue> {
            self.renderer
                .set_particle_time(seconds)
                .map_err(JsValue::from_str)
        }

        pub fn render_camera(
            &mut self,
            commands: &[u8],
            nodes: &[f32],
            projection: &[f32],
            width: u32,
            height: u32,
        ) -> Result<(), JsValue> {
            if !matches!(projection.len(), 5 | 12) {
                return Err(JsValue::from_str("Invalid camera projection"));
            }
            let p = threex_core::Perspective {
                fov: projection[0],
                aspect: projection[1],
                near: projection[2],
                far: projection[3],
                zoom: projection[4],
            };
            let vp = p
                .view_projection_with_offset(nodes, projection[5..].try_into().ok())
                .map_err(|e| JsValue::from_str(&format!("Invalid camera: {e:?}")))?;
            let flat: [f32; 16] = std::array::from_fn(|i| vp[i / 4][i % 4]);
            self.render(commands, &flat, width, height)
        }
        pub fn render(
            &mut self,
            commands: &[u8],
            vp: &[f32],
            width: u32,
            height: u32,
        ) -> Result<(), JsValue> {
            if self.device_lost() {
                return Err(JsValue::from_str("WebGPU device lost"));
            }
            if vp.len() != 16 || vp.iter().any(|v| !v.is_finite()) {
                return Err(JsValue::from_str("Invalid camera"));
            }
            if width == 0 || height == 0 {
                return self
                    .scene
                    .apply(commands)
                    .map_err(|e| JsValue::from_str(&e));
            }
            let limit = self.renderer.device.limits().max_texture_dimension_2d;
            if width > limit || height > limit {
                return Err(JsValue::from_str("Viewport exceeds device limits"));
            }
            // wgpu's browser backend unwraps getCurrentTexture exceptions.
            // Restore an unconfigured context before asking wgpu for the frame.
            let unconfigured = match &self.canvas_configuration {
                Some((context, get_configuration)) => get_configuration.call0(context)?.is_null(),
                None => false,
            };
            if unconfigured || self.config.width != width || self.config.height != height {
                self.config.width = width;
                self.config.height = height;
                self.surface.configure(&self.renderer.device, &self.config);
            }
            let frame = match self.surface.get_current_texture() {
                Ok(frame) => frame,
                Err(wgpu::SurfaceError::Lost | wgpu::SurfaceError::Outdated) => {
                    self.surface.configure(&self.renderer.device, &self.config);
                    self.surface
                        .get_current_texture()
                        .map_err(|e| JsValue::from_str(&e.to_string()))?
                }
                Err(error) => return Err(JsValue::from_str(&error.to_string())),
            };
            // Do not consume scene commands if frame acquisition failed.
            self.scene
                .apply(commands)
                .map_err(|e| JsValue::from_str(&e))?;
            self.renderer.render(
                &self.scene,
                &frame.texture.create_view(&Default::default()),
                width,
                height,
                vp.try_into().unwrap(),
            );
            frame.present();
            Ok(())
        }
    }
    impl Drop for Runtime {
        fn drop(&mut self) {
            self.renderer.device.destroy();
        }
    }

    async fn create_runtime(
        target: wgpu::SurfaceTarget<'static>,
        context: Option<js_sys::Object>,
    ) -> Result<Runtime, JsValue> {
        let instance = wgpu::Instance::new(&wgpu::InstanceDescriptor {
            backends: wgpu::Backends::BROWSER_WEBGPU,
            ..Default::default()
        });
        let surface = instance
            .create_surface(target)
            .map_err(|e| JsValue::from_str(&e.to_string()))?;
        let adapter = instance
            .request_adapter(&wgpu::RequestAdapterOptions {
                compatible_surface: Some(&surface),
                ..Default::default()
            })
            .await
            .map_err(|e| JsValue::from_str(&e.to_string()))?;
        let (device, queue) = adapter
            .request_device(&wgpu::DeviceDescriptor::default())
            .await
            .map_err(|e| JsValue::from_str(&e.to_string()))?;
        let device_lost = Arc::new(AtomicBool::new(false));
        let lost = Arc::clone(&device_lost);
        device.set_device_lost_callback(move |_, _| lost.store(true, Ordering::Relaxed));
        let config = surface
            .get_default_config(&adapter, 1, 1)
            .ok_or_else(|| JsValue::from_str("No surface format"))?;
        surface.configure(&device, &config);
        let renderer = threex_renderer::Renderer::new(device, queue, config.format);
        let canvas_configuration = context.and_then(|context| {
            let get_configuration =
                js_sys::Reflect::get(&context, &JsValue::from_str("getConfiguration"))
                    .ok()?
                    .dyn_into::<js_sys::Function>()
                    .ok()?;
            Some((context, get_configuration))
        });
        Ok(Runtime {
            scene: Default::default(),
            device_lost,
            renderer,
            surface,
            config,
            canvas_configuration,
        })
    }
}
