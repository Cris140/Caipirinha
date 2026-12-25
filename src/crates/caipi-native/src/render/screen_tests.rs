//! What those outside are given to show.
use super::super::testgpu::Gpu;
use super::*;
use crate::outside::heard;

fn plane(object: &usize, colours: u32) -> Plane {
    Plane { token: 0, count: 1, resources: object, part: [0; 2], colours, rest: [0; 7] }
}

#[test]
fn a_present_names_its_picture_and_what_lies_over_it() {
    let Some(gpu) = Gpu::get() else { return };
    let textures = Arc::new(Textures::new(&gpu.device).unwrap());
    let screen = Screen::new(&gpu.device, textures.clone());
    let (scene, over, bright, odd, unknown) = (0x100usize, 0x200usize, 0x300usize, 0x400usize, 0x500usize);
    let texture = |object: usize, [width, height]: [u32; 2], format: u32| textures.of(object, &[3, 0, 0, 0, width, 0, height, 1 | 1 << 16, format, 1, 0, 0, 5, 0]).unwrap();
    let made = [texture(scene, [16, 8], 28), texture(over, [32, 16], 29), texture(bright, [16, 8], 24), texture(odd, [16, 8], 34)];
    // SAFETY: pictures of the test's, there for the calls.
    let show = |planes: &[Plane]| unsafe { screen.show(planes.len() as u32, planes.as_ptr()) };
    show(&[plane(&scene, 0), plane(&over, 0)]);
    show(&[plane(&scene, 0)]);
    // The picture for a bright screen comes second, and the interface lies over it.
    show(&[plane(&over, 0), plane(&bright, BRIGHT)]);
    // (These are not shown.)
    show(&[plane(&unknown, 0)]);
    show(&[plane(&odd, 0)]);
    show(&[]);
    let shown = heard::SHOWN.take();
    let what: Vec<_> = shown.iter().map(|(objects, hdr10, _)| (&objects[..], *hdr10)).collect();
    assert_eq!(what, [(&[scene, over][..], false), (&[scene], false), (&[bright, over], true)]);
    assert!(shown.windows(2).all(|two| two[0].2 < two[1].2), "{shown:?}");
    let line = screen.line();
    assert!(line.starts_with("screen: 3 frames shown, 2 with something"), "{line}");
    assert!(line.contains("\"no window shows format 34\": 1") && line.contains("\"nothing was drawn into its picture\": 1"), "{line}");
    // What was shown stays for some frames.
    let held = |t: &Arc<Tex>| Arc::strong_count(t);
    let before = held(&made[0]);
    (0..IN_THE_AIR).for_each(|_| show(&[plane(&bright, BRIGHT)]));
    assert!(held(&made[0]) < before && lock(&screen.0).air.len() == IN_THE_AIR);
}
