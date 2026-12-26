//! Offscreen validation for the same player draw path used by the game.

use std::{
    sync::{Arc, mpsc},
    time::Duration,
};

use glam::{Mat4, Vec3};
use wgpu::util::DeviceExt;

use super::{
    CameraUniform, FogUniform, LocalPlayerGpu, depth_view, make_terrain_pipeline, perspective,
};

#[test]
#[ignore = "requires a GPU; does not open a window"]
fn local_player_skin_is_visible_and_respects_depth() {
    pollster::block_on(async {
        let mut descriptor = wgpu::InstanceDescriptor::new_without_display_handle();
        descriptor.backends = wgpu::Backends::DX12 | wgpu::Backends::VULKAN;
        let instance = wgpu::Instance::new(descriptor);
        let adapter = instance
            .request_adapter(&wgpu::RequestAdapterOptions {
                power_preference: wgpu::PowerPreference::HighPerformance,
                compatible_surface: None,
                force_fallback_adapter: false,
                apply_limit_buckets: false,
            })
            .await
            .unwrap();
        let (device, queue) = adapter
            .request_device(&wgpu::DeviceDescriptor::default())
            .await
            .unwrap();
        let validation = device.push_error_scope(wgpu::ErrorFilter::Validation);
        let uniform_layout = |label, visibility| {
            device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
                label: Some(label),
                entries: &[wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: false,
                        min_binding_size: None,
                    },
                    count: None,
                }],
            })
        };
        let player_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("player test binding layout"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::VERTEX,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: false,
                        min_binding_size: None,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: true },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 2,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                    count: None,
                },
            ],
        });
        let light_layout =
            uniform_layout("player test lightmap layout", wgpu::ShaderStages::VERTEX);
        let fog_layout = uniform_layout(
            "player test fog layout",
            wgpu::ShaderStages::VERTEX_FRAGMENT,
        );
        let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("player test pipeline layout"),
            bind_group_layouts: &[Some(&player_layout), Some(&light_layout), Some(&fog_layout)],
            immediate_size: 0,
        });
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("player test terrain shader"),
            source: wgpu::ShaderSource::Wgsl(include_str!("shader.wgsl").into()),
        });
        let format = wgpu::TextureFormat::Rgba8Unorm;
        let opaque = make_terrain_pipeline(&device, &layout, &shader, format, false);
        let translucent = make_terrain_pipeline(&device, &layout, &shader, format, true);
        let camera = CameraUniform {
            view_projection: (perspective(70.0, 1.0)
                * Mat4::look_to_rh(Vec3::new(0.0, 1.0, 3.0), Vec3::NEG_Z, Vec3::Y))
            .to_cols_array_2d(),
            viewport: [128.0, 128.0],
            padding: [0.0; 2],
        };
        let buffer = |label, contents: &[u8]| {
            device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
                label: Some(label),
                contents,
                usage: wgpu::BufferUsages::UNIFORM,
            })
        };
        let camera_buffer = buffer("player test camera", bytemuck::bytes_of(&camera));
        let light_buffer = buffer(
            "player test light",
            bytemuck::cast_slice(&[[1.0_f32; 4]; 256]),
        );
        let fog_buffer = buffer(
            "player test fog",
            bytemuck::bytes_of(&FogUniform {
                eye: [0.0; 4],
                color: [0.0; 4],
                range: [0.0; 4],
            }),
        );
        let bind_uniform = |label, layout: &wgpu::BindGroupLayout, buffer: &wgpu::Buffer| {
            device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some(label),
                layout,
                entries: &[wgpu::BindGroupEntry {
                    binding: 0,
                    resource: buffer.as_entire_binding(),
                }],
            })
        };
        let light = bind_uniform("player test light binding", &light_layout, &light_buffer);
        let fog = bind_uniform("player test fog binding", &fog_layout, &fog_buffer);
        let skin = Arc::new(crate::player_skin::PlayerSkin {
            image: image::RgbaImage::from_pixel(64, 64, image::Rgba([240, 32, 16, 255])),
            slim: false,
        });
        let skin_size = wgpu::Extent3d {
            width: 64,
            height: 64,
            depth_or_array_layers: 1,
        };
        let skin_texture = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("player test skin"),
            size: skin_size,
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8UnormSrgb,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        });
        queue.write_texture(
            wgpu::TexelCopyTextureInfo {
                texture: &skin_texture,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            skin.image.as_raw(),
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(256),
                rows_per_image: Some(64),
            },
            skin_size,
        );
        let skin_view = skin_texture.create_view(&wgpu::TextureViewDescriptor::default());
        let sampler = device.create_sampler(&wgpu::SamplerDescriptor::default());
        let binding = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("player test skin binding"),
            layout: &player_layout,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: camera_buffer.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::TextureView(&skin_view),
                },
                wgpu::BindGroupEntry {
                    binding: 2,
                    resource: wgpu::BindingResource::Sampler(&sampler),
                },
            ],
        });
        let (vertices, base_count) = crate::player_preview::world_player(
            false,
            Vec3::ZERO,
            0.0,
            0.0,
            0.0,
            0.0,
            0.0,
            false,
            false,
            u32::MAX,
        );
        let vertices_buffer = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("player test vertices"),
            contents: bytemuck::cast_slice(&vertices),
            usage: wgpu::BufferUsages::VERTEX,
        });
        let player = LocalPlayerGpu {
            skin,
            binding,
            vertices: vertices_buffer,
            base_count,
            vertex_count: vertices.len() as u32,
        };
        let size = wgpu::Extent3d {
            width: 128,
            height: 128,
            depth_or_array_layers: 1,
        };
        let color = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("player test color"),
            size,
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        let color_view = color.create_view(&wgpu::TextureViewDescriptor::default());
        let depth = depth_view(&device, 128, 128);
        let readback = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("player test readback"),
            size: 128 * 128 * 4,
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });
        let render = |clear_depth| {
            let mut encoder =
                device.create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
            {
                let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                    label: Some("player test pass"),
                    color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                        view: &color_view,
                        depth_slice: None,
                        resolve_target: None,
                        ops: wgpu::Operations {
                            load: wgpu::LoadOp::Clear(wgpu::Color::BLACK),
                            store: wgpu::StoreOp::Store,
                        },
                    })],
                    depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                        view: &depth,
                        depth_ops: Some(wgpu::Operations {
                            load: wgpu::LoadOp::Clear(clear_depth),
                            store: wgpu::StoreOp::Store,
                        }),
                        stencil_ops: None,
                    }),
                    timestamp_writes: None,
                    occlusion_query_set: None,
                    multiview_mask: None,
                });
                player.draw(&mut pass, &opaque, &translucent, &light, &fog);
            }
            encoder.copy_texture_to_buffer(
                wgpu::TexelCopyTextureInfo {
                    texture: &color,
                    mip_level: 0,
                    origin: wgpu::Origin3d::ZERO,
                    aspect: wgpu::TextureAspect::All,
                },
                wgpu::TexelCopyBufferInfo {
                    buffer: &readback,
                    layout: wgpu::TexelCopyBufferLayout {
                        offset: 0,
                        bytes_per_row: Some(512),
                        rows_per_image: Some(128),
                    },
                },
                size,
            );
            queue.submit([encoder.finish()]);
            let (sender, receiver) = mpsc::channel();
            readback
                .slice(..)
                .map_async(wgpu::MapMode::Read, move |result| {
                    let _ = sender.send(result);
                });
            device
                .poll(wgpu::PollType::Wait {
                    submission_index: None,
                    timeout: Some(Duration::from_secs(15)),
                })
                .unwrap();
            receiver
                .recv_timeout(Duration::from_secs(15))
                .unwrap()
                .unwrap();
            let data = readback.slice(..).get_mapped_range().unwrap();
            let red_pixels = data
                .chunks_exact(4)
                .filter(|pixel| pixel[0] > 30 && u16::from(pixel[0]) > u16::from(pixel[1]) * 2)
                .count();
            drop(data);
            readback.unmap();
            red_pixels
        };
        let visible = render(1.0);
        let occluded = render(0.0);
        assert!(visible > 200, "player produced only {visible} red pixels");
        assert_eq!(occluded, 0, "player was drawn through the depth buffer");
        if let Some(error) = validation.pop().await {
            panic!("GPU validation failed: {error}");
        }
    });
}
