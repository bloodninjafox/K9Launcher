use super::*;
use windows::Win32::Foundation::RECT;

const COLOR: DXGI_FORMAT = DXGI_FORMAT_R8G8B8A8_UNORM;
const COPY: D3D12_RESOURCE_STATES = D3D12_RESOURCE_STATE_COPY_SOURCE;
const TARGET: D3D12_RESOURCE_STATES = D3D12_RESOURCE_STATE_RENDER_TARGET;

fn target(host: &Host, [width, height]: [u32; 2], format: DXGI_FORMAT) -> ID3D12Resource {
    let heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() };
    let desc = D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
        Width: u64::from(width),
        Height: height,
        DepthOrArraySize: 1,
        MipLevels: 1,
        Format: format,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Flags: D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET,
        ..Default::default()
    };
    let mut texture: Option<ID3D12Resource> = None;
    // SAFETY: single-sample default-heap render target on the test device.
    unsafe { host.device.CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE, &desc, TARGET, None, &mut texture) }.unwrap();
    texture.unwrap()
}

#[test]
#[ignore = "requires NVIDIA D3D12, NGX and nvngx_latewarp.dll in a fresh process"]
fn latewarp_moves_a_scene_edge_opposite_camera_yaw() {
    const SIZE: [u32; 2] = [1280, 720];
    const DEPTH: [u32; 2] = [640, 360];
    const READ: D3D12_RESOURCE_STATES = D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE;
    const WRITE: D3D12_RESOURCE_STATES = D3D12_RESOURCE_STATE_UNORDERED_ACCESS;

    let host = crate::host::host().expect("D3D12 device");
    eprintln!("{}", crate::dlss::prepare().expect("NGX initialization"));
    let mut warp = NgxLatewarpState::new().expect("latewarp parameter allocation");
    let mut engine = FrameWarpEngine::new();
    assert!(engine.ensure_output(&host.device, SIZE, COLOR));
    let output = engine.output.as_ref().unwrap();
    let scene = target(host, SIZE, COLOR);
    let depth = target(host, DEPTH, DXGI_FORMAT_R32_FLOAT);
    let list = host.new_list().unwrap();
    let mid = SIZE[0] as i32 / 2;
    let right = RECT { left: mid, top: 0, right: SIZE[0] as i32, bottom: SIZE[1] as i32 };
    // SAFETY: live targets and independent RTV slots, consumed on this open list.
    unsafe {
        let rtv = host.rtv(0, Some(&scene), None);
        list.list.ClearRenderTargetView(rtv, &[1., 0., 0., 1.], None);
        list.list.ClearRenderTargetView(rtv, &[0., 1., 0., 1.], Some(&[right]));
        list.list.ClearRenderTargetView(host.rtv(1, Some(&depth), None), &[0.5; 4], None);
        list.list.ResourceBarrier(&[transition(&scene, TARGET, READ), transition(&depth, TARGET, READ)]);
    }
    list.close();
    host.execute(&[&list]);
    let rendered = tests::test_view([0.; 3], 0., 0.);
    for yaw in [1.0_f64.to_radians(), -1.0_f64.to_radians()] {
        list.reset();
        let target = tests::test_view([0.; 3], yaw, 0.);
        // SAFETY: the output starts in WARP_READ and each readback restores it.
        unsafe { list.list.ResourceBarrier(&[transition(output, WARP_READ, WRITE)]) };
        assert!(warp.evaluate(&list.list, &scene, &depth, output, SIZE, DEPTH, true, &target, &rendered));
        unsafe { list.list.ResourceBarrier(&[transition(output, WRITE, COPY)]) };
        let (buffer, layout) = crate::capture::read_back(&host.device, &list.list, output).unwrap();
        unsafe { list.list.ResourceBarrier(&[transition(output, COPY, WARP_READ)]) };
        list.close();
        host.execute(&[&list]);
        let mut ptr = std::ptr::null_mut();
        let offset = layout.Offset as usize + (SIZE[1] as usize / 2) * layout.Footprint.RowPitch as usize;
        // SAFETY: execute waited for this copy. Read only one complete RGBA8 scanline before unmapping.
        let row = unsafe {
            host.device.GetDeviceRemovedReason().unwrap();
            buffer.Map(0, None, Some(&mut ptr)).unwrap();
            let bytes = std::slice::from_raw_parts(ptr.cast::<u8>().add(offset), SIZE[0] as usize * 4).to_vec();
            buffer.Unmap(0, None);
            bytes
        };
        // test_view's horizontal focal length is half the output width in pixels.
        let expected = (f64::from(mid) * (1.0 - yaw.tan())).round() as i32;
        let edge = row.chunks_exact(4).enumerate().skip(mid as usize - 32).take(64)
            .find(|(_, p)| p[1] > 127).expect("green half missing").0 as i32;
        eprintln!("yaw {:.1} deg, expected edge {expected}, measured {edge}", yaw.to_degrees());
        assert!((edge - expected).abs() <= 2);
        assert!(row[(mid as usize - 32) * 4] > 240 && row[(mid as usize + 32) * 4 + 1] > 240);
    }
    drop(warp);
    check_presentation(host);
}

// Use the live Reflex and DLSS gates and the normal camera predictor at the
// launcher's 4K output size. Only the scene, depth and stick events are synthetic.
fn check_presentation(host: &Host) {
    const SIZE: [u32; 2] = [3840, 2160];
    const DEPTH: [u32; 2] = [2560, 1440];
    const FORMAT: DXGI_FORMAT = DXGI_FORMAT_R10G10B10A2_UNORM;
    let _ = now_ns();
    crate::reflex::tick_begin();
    crate::reflex::tick_end();
    assert!(wants_inputs(), "Reflex status {}", crate::reflex::status());
    assert!(!capturing());
    record_stick(0.20, 0.);
    assert!(!capturing());
    record_stick(0.60, 0.);
    assert!(capturing());
    set_menu_locked(true);
    assert!(!wants_inputs());
    set_menu_locked(false);
    assert!(!capturing());
    record_stick(0., 0.);
    let scene = target(host, SIZE, FORMAT);
    let depth = target(host, DEPTH, DXGI_FORMAT_R32_FLOAT);
    let list = host.new_list().unwrap();
    let right = RECT { left: 1920, top: 0, right: 3840, bottom: 2160 };
    let dest = D3D12_RESOURCE_STATE_COPY_DEST;
    // SAFETY: this test owns the textures until execution finishes.
    unsafe {
        let rtv = host.rtv(0, Some(&scene), None);
        list.list.ClearRenderTargetView(rtv, &[1., 0., 0., 1.], None);
        list.list.ClearRenderTargetView(rtv, &[0., 1., 0., 1.], Some(&[right]));
        list.list.ClearRenderTargetView(host.rtv(1, Some(&depth), None), &[0.5; 4], None);
        list.list.ResourceBarrier(&[
            transition(&scene, TARGET, dest),
            transition(&depth, TARGET, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE),
        ]);
    }
    std::thread::sleep(std::time::Duration::from_millis(46));
    let mut c = snapshot_consumed();
    c.frame_ns -= 40_000_000;
    let mut inputs = WarpFrameInputs {
        depth, depth_size: DEPTH, depth_inverted: true, reset: false,
        view: tests::test_view([0.; 3], 0., 0.), consumed: c,
    };
    assert!(record_warp(host, &list.list, &scene, dest, SIZE, FORMAT, &inputs).is_none());
    inputs.consumed = ConsumedInput { frame_ns: c.frame_ns + 33_000_000, stick_x: 10000, ..c };
    inputs.view = tests::test_view([0.; 3], 0.01, 0.);
    publish_view(Some(tests::test_view([0.; 3], 0.02, 0.)), ConsumedInput {
        frame_ns: c.frame_ns + 39_000_000, stick_x: 20000, ..c
    });
    let output = record_warp(host, &list.list, &scene, dest, SIZE, FORMAT, &inputs).expect("eligible 4K warp");
    // SAFETY: only this test reads the compositor input back to the CPU.
    unsafe {
        list.list.ResourceBarrier(&[
            transition(&scene, SCENE_READ, dest),
            transition(&output, WARP_READ, COPY),
        ]);
    }
    let (buffer, layout) = crate::capture::read_back(&host.device, &list.list, &output).unwrap();
    unsafe { list.list.ResourceBarrier(&[transition(&output, COPY, WARP_READ)]) };
    list.close();
    host.execute(&[&list]);
    let mut ptr = std::ptr::null_mut();
    let offset = layout.Offset as usize + 1080 * layout.Footprint.RowPitch as usize;
    // SAFETY: completed readback of a 3840-wide RGB10A2 scanline.
    let edge = unsafe {
        host.device.GetDeviceRemovedReason().unwrap();
        buffer.Map(0, None, Some(&mut ptr)).unwrap();
        let line = std::slice::from_raw_parts(ptr.cast::<u8>().add(offset).cast::<u32>(), 3840);
        let edge = (1904..1936).find(|&x| ((line[x] >> 10) & 1023) > 511);
        buffer.Unmap(0, None);
        edge.unwrap()
    };
    eprintln!("4K RGB10A2 + Reflex + predicted camera: edge 1920 -> {edge}");
    assert!((1910..1920).contains(&edge));
    assert!(!source_changed(SIZE, FORMAT));
    assert!(source_changed([1920, 1080], FORMAT));
    assert!(source_changed(SIZE, COLOR));
    before_resize();
    assert!(!source_changed([1920, 1080], FORMAT));
}

#[test]
#[ignore = "requires D3D12"]
fn composite_keeps_the_hud_fixed_over_a_shifted_half_size_scene() {
    let host = crate::host::host().unwrap();
    assert!(crate::planes::warp_ready(&host.device, COLOR, true));
    assert!(crate::planes::warp_ready(&host.device, COLOR, false));
    let [picture, bare, warped] = std::array::from_fn(|_| target(host, [128, 72], COLOR));
    let back = target(host, [64, 36], COLOR);
    let list = host.new_list().unwrap();
    let cmd = &list.list;
    // SAFETY: all resources stay alive through execution, in the layouts composite expects.
    unsafe {
        for (texture, left) in [(&picture, 64), (&bare, 64), (&warped, 48)] {
            let rtv = host.rtv(0, Some(texture), None);
            let green = RECT { left, top: 0, right: 128, bottom: 72 };
            cmd.ClearRenderTargetView(rtv, &[1., 0., 0., 1.], None);
            cmd.ClearRenderTargetView(rtv, &[0., 1., 0., 1.], Some(&[green]));
        }
        let hud = RECT { left: 72, top: 28, right: 88, bottom: 44 };
        cmd.ClearRenderTargetView(host.rtv(0, Some(&picture), None), &[0., 0., 1., 1.], Some(&[hud]));
        cmd.ResourceBarrier(&[
            transition(&picture, TARGET, D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE),
            transition(&bare, TARGET, SCENE_READ),
            transition(&warped, TARGET, WARP_READ),
        ]);
        super::composite(host, cmd, &back, [64, 36], COLOR, &picture, Some(&bare), &warped);
        cmd.ResourceBarrier(&[transition(&back, TARGET, COPY)]);
    }
    let (buffer, layout) = crate::capture::read_back(&host.device, cmd, &back).unwrap();
    list.close();
    host.execute(&[&list]);
    let mut ptr = std::ptr::null_mut();
    let offset = layout.Offset as usize + 18 * layout.Footprint.RowPitch as usize;
    // SAFETY: execute waited for the 64 x 36 RGBA8 copy. All samples lie on row 18.
    let pixels = unsafe {
        host.device.GetDeviceRemovedReason().unwrap();
        buffer.Map(0, None, Some(&mut ptr)).unwrap();
        let samples = [12usize, 28, 40].map(|x| ptr.cast::<u8>().add(offset + x * 4).cast::<[u8; 4]>().read());
        buffer.Unmap(0, None);
        samples
    };
    assert_eq!(pixels, [[255, 0, 0, 255], [0, 255, 0, 255], [0, 0, 255, 255]]);
}
