#![cfg(target_os = "macos")]
mod support;
use ev_draw::chunk::ChunkBuilder;
use ev_draw::color::{Paint, Palette, Rgba};
use ev_draw::frame::Slot;
use ev_draw::geom::{Point, Rect, Scale, Size};
use ev_draw::instance::Instance;
use support::{env, text_chunk, WHITE, BLUE, RED};
use std::time::Instant;

#[test]
fn dot_owned_damage_probe() {
    let Some(mut env) = env(1<<18, 512) else { panic!("no Metal device") };
    let mut builder = ChunkBuilder::new();
    for i in 0..20 {
        builder.back(Instance::quad(Rect::new(i as f32 * 18., 0., 18., 18.), Paint::Literal(Rgba::hex(0x233040ff))).radius(2.));
    }
    let background = builder.finish(Size::new(360., 20.), &env.arena);
    let words = text_chunk(&env.arena, &env.atlas, "Native retained text 0123456789: rendering, input, scroll, cache.", Point::new(0.,3.), Scale(2.), None, Paint::Literal(WHITE));
    let palette=Palette::default();
    let mut targets=[env.target(3024,1964),env.target(3024,1964)];
    let mode=std::env::var("DOT_DAMAGE_MODE").unwrap_or_else(|_| "partial".into());
    let rounds=std::env::var("DOT_DAMAGE_ROUNDS").ok().and_then(|s|s.parse::<usize>().ok()).unwrap_or(300);
    let mut cpu=Vec::new();let mut gpu=Vec::new();
    let mut draw_calls=Vec::new();
    for n in 0..rounds + 12 {
        env.begin(1512.,982.,2.,BLUE);
        for col in 0..4 {
            for row in 0..49 {
                let x=col as f32*378.; let y=row as f32*20.;
                let slot=env.frame.slot(Slot::new(Point::new(x,y),Rect::new(x,y,378.,20.),1.));
                env.frame.draw(&background,slot);
                env.frame.draw(&words,slot);
            }
        }
        if n % 2 == 1 {
            let slot=env.frame.slot(Slot::new(Point::new(0.,0.),Rect::new(0.,0.,1512.,982.),1.));
            env.frame.over(Instance::quad(Rect::new(25.,5.,1.,12.),Paint::Literal(RED)),slot);
        }
        let at=if mode=="full" {n%2}else{0};
        let before=env.renderer.submitted_serial();
        let start=Instant::now();
        let stats=env.render_into(&mut targets[at],&palette);
        let elapsed=start.elapsed();
        assert!(!stats.skipped);
        assert!(env.renderer.submitted_serial()>before);
        env.wait();
        let interval=env.renderer.last_gpu_time().expect("positive GPU interval");
        if n >= 12 {
            cpu.push(elapsed.as_nanos());gpu.push(interval.as_nanos());draw_calls.push(stats.draw_calls);
            // One background and one foreground batch, optional caret,
            // plus the explicit scissored clear on every partial frame.
            assert_eq!(stats.draw_calls,2+u32::from(n%2==1)+u32::from(mode=="partial"));
        }
    }
    let actual=env.read(&mut targets[if mode=="full"{(rounds+11)%2}else{0}]);
    let (reference,full)=env.render(&palette);
    actual.assert_same(&reference,"same final pixels as fresh target");
    let spread=|mut v:Vec<u128>|{v.sort_unstable();(v[v.len()/2],v[(v.len()*95/100).min(v.len()-1)],v[(v.len()*99/100).min(v.len()-1)])};
    let expected=full.draw_calls+u32::from(mode=="partial");
    assert_eq!(*draw_calls.last().unwrap(),expected);
    println!("mode={mode} samples={rounds} cpu_ns={:?} gpu_ns={:?} final_calls={} reference_full_calls={} pixel_parity=true",spread(cpu),spread(gpu),draw_calls.last().unwrap(),full.draw_calls);
}
