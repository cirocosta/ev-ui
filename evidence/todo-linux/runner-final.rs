#[test]
#[allow(unsafe_code)] // isolated scratch process owns the only offscreen SDL context
fn capture_linux_todo() {
    use std::{sync::Arc, time::{Duration, Instant}};
    use crate::common::events::{pointer_down, pointer_up, text_commit, key_down, scroll};
    use ev_ui::{Driver, Presenter, Theme, Role};
    use ev_ui::draw::{arena::Arena, atlas::Atlas, color::Palette, frame::Frame, image::ImageStore,
        linux_egl::{GraphicsConfig, GraphicsWorker, RetainedBlocks}, render::RenderStats,
        text::LinuxShaper};
    use ev_ui::host::{Event, FrameTime, Key, Script, Window, WindowOptions};
    struct Offscreen(GraphicsWorker, u64);
    impl Presenter for Offscreen {
        fn present(&mut self, f: &Frame, p: &Palette, _: &mut dyn Window, _: &FrameTime) -> RenderStats {
            self.1 = self.0.try_submit(f,p).unwrap().expect("worker idle at admission");
            RenderStats::default()
        }
        fn serial(&self) -> u64 { self.1 }
    }

    let size = (420, 300);
    let blocks = Arc::new(RetainedBlocks::default());
    let arena = Arena::new(blocks.clone(), 4096);
    let atlas = Atlas::default();
    let worker = unsafe { GraphicsWorker::start_x11_with_title(
        GraphicsConfig { blocks, arena: arena.clone(), atlas: atlas.clone(), pixel_size: (size.0*2,size.1*2), images: ImageStore::new() },
        c"ev-ui todo capture", || {}
    ).unwrap() };
    let shaper = Arc::new(LinuxShaper::new());
    let theme = Theme::dark(&*shaper);
    let driver = Driver::new(app::Todo::default(), Offscreen(worker,0), shaper, atlas, arena,
        WindowOptions { size: (420.0,300.0), ..WindowOptions::default() }, theme);
    let mut script = Script::new(driver);
    let window = script.windows()[0];
    script.send(window, Event::Resized {size:(420.0,300.0),scale:2.0});
    let mut frames=0;
    let mut timing=Vec::new();
    let dest=std::env::var("TODO_EVIDENCE").unwrap();
    let mut capture = |s: &mut Script<Driver<app::Todo,Offscreen>>, record: bool| -> bool {
        let t=Instant::now();
        let ran=s.frame(window);
        let elapsed=t.elapsed();
        if !ran {return false;}
        if record {timing.push(elapsed.as_nanos());}
        let p=s.handler_mut().presenter_mut();
        let until=Instant::now()+Duration::from_secs(3);
        loop {
            if let Some(r)=p.0.try_reap().unwrap() {
                assert_eq!(r.serial,p.1);
                assert!(r.discarded.is_none() && !r.image_upload_pending);
                let mut pixels=r.pixels.expect("RGBA readback");
                // ReadPixels origin is bottom left; PNG rows start at the top.
                let stride = 840 * 4;
                for y in 0..300 {
                    let opposite = 599-y;
                    let (top, bottom) = pixels.split_at_mut(opposite*stride);
                    top[y*stride..(y+1)*stride].swap_with_slice(&mut bottom[..stride]);
                }
                assert_eq!(pixels.len(),840*600*4);
                if !record {
                    let file=std::fs::File::create(format!("{dest}/frame-{frames:03}.png")).unwrap();
                    let mut enc=png::Encoder::new(file,840,600);
                    enc.set_color(png::ColorType::Rgba);
                    enc.set_depth(png::BitDepth::Eight);
                    enc.write_header().unwrap().write_image_data(&pixels).unwrap();
                    frames+=1;
                }
                break;
            }
            assert!(Instant::now()<until);
            std::thread::sleep(Duration::from_micros(150));
        }
        true
    };
    capture(&mut script,false);
    let r=script.handler().geometry().iter().find(|n| n.role()==Role::TextField).unwrap().rect();
    for event in [pointer_down(r.x+8.0,r.y+8.0),pointer_up(r.x+8.0,r.y+8.0)]{script.send(window,event);}
    capture(&mut script,false);
    for task in ["Sketch the interaction","Build the first version","Test it on Linux","Share the result"] {
        let mut text=String::new();
        for c in task.chars() {
            text.push(c);
            script.send(window,text_commit(&c.to_string()));
            capture(&mut script,false);
        }
        script.send(window,key_down(Key::Enter));
        while capture(&mut script,false){}
    }
    let row=script.handler().geometry().iter().find(|n| n.role()==Role::Button && n.label()=="Test it on Linux").unwrap().rect();
    for event in [pointer_down(row.x+10.0,row.y+9.0),pointer_up(row.x+10.0,row.y+9.0)] {
        script.send(window,event);
        capture(&mut script,false);
    }
    assert!(script.handler().geometry().iter().any(|n| n.label()=="✓"));
    // Scroll a longer list and measure only the script frame call, not GPU readback or OS presentation.
    for _ in 0..24 {
        for event in [pointer_down(r.x+8.0,r.y+8.0),pointer_up(r.x+8.0,r.y+8.0)] {script.send(window,event);}
        script.send(window,text_commit("Another item"));
        script.send(window,key_down(Key::Enter));
        while capture(&mut script,true){}
    }
    for tick in 0..180 {
        let dy=if tick/12%2==0 {-10.0}else{10.0};
        script.send(window,scroll(95.0,180.0,0.0,dy));
        capture(&mut script,true);
    }
    timing.sort_unstable();
    eprintln!("linux software GL: samples={} p50_ns={} p95_ns={} max_ns={}",timing.len(),timing[timing.len()/2],timing[timing.len()*95/100],timing[timing.len()-1]);
}

