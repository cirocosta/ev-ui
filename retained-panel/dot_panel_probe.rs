#![cfg(target_os = "macos")]
mod support;
use ev_draw::{chunk::{Chunk,ChunkBuilder}, color::{Paint,Palette}, frame::{Frame,Slot,SlotId}, geom::{Point,Rect,Scale,Size}, instance::Instance};
use support::{env,text_chunk,BLACK,BLUE,WHITE,RED};
use std::{hint::black_box,time::Instant};
#[global_allocator]
static ALLOC: ev_gauge::alloc::Counting = ev_gauge::alloc::Counting;
const W:f32=640.; const H:f32=360.; const PANEL:f32=240.;
fn panel_slot(x:f32)->Slot { Slot::new(Point::new(x,0.),Rect::new(0.,0.,W,H),1.) }
fn fill(f:&mut Frame,rows:&Chunk,tail:&[Chunk;2],panel:&[Chunk],scale:f32,x:f32,phase:usize)->SlotId {
    f.begin(Size::new(W,H),Scale(scale),BLUE);
    for row in 0..36 { for column in 0..2 { let x=column as f32*200.;let y=row as f32*10.;let s=f.slot(Slot::new(Point::new(x,y),Rect::new(x,y,200.,10.),1.));f.draw(if row==35 && column==1 {&tail[phase]}else{rows},s); }}
    f.layer(); let slot=f.slot(panel_slot(x)); for chunk in panel {f.draw(chunk,slot);} slot
}
fn make_scene(env:&support::Env,scale:f32)->(Chunk,[Chunk;2],Vec<Chunk>) {
    let text=|s:&str,p:Point|text_chunk(&env.arena,&env.atlas,s,p,Scale(scale),None,Paint::Literal(WHITE));
    let rows=text("Streaming chat | retained",Point::new(0.,0.));
    let tail=[text("streaming...",Point::new(0.,0.)),text("streaming done",Point::new(0.,0.))];
    let mut b=ChunkBuilder::new();b.back(Instance::quad(Rect::new(0.,0.,PANEL,H),RED.into()));
    let mut panel=vec![b.finish(Size::new(PANEL,H),&env.arena)];
    for i in 0..30 {panel.push(text("Details: retained row",Point::new(12.,i as f32*12.)));}
    (rows,tail,panel)
}
#[test]
fn dot_panel_pixels() {
    let mut env=env(1<<18,512).expect("Metal device"); let palette=Palette::default();
    for scale in [1.,2.] {let (rows,tail,panel)=make_scene(&env,scale); let mut other=Frame::new();
        let mut phase=0;let mut slot=fill(&mut env.frame,&rows,&tail,&panel,scale,400.,phase);
        for (n,x) in [400.,400.10,400.20,400.30,401.,470.,639.,640.,600.,400.].into_iter().enumerate() {
            // New stream content invalidates the span list; this must rebuild.
            if n==5 {phase=1;slot=fill(&mut env.frame,&rows,&tail,&panel,scale,x,phase);} else {*env.frame.slot_mut(slot)=panel_slot(x);}
            fill(&mut other,&rows,&tail,&panel,scale,x,phase);let sig=env.frame.spans_signature();
            assert!(env.frame.same_draws(&other));assert_eq!(sig,other.spans_signature());
            let (retained,first)=env.render(&palette);assert_eq!(first.index_list_reused,n!=0 && n!=5);assert_eq!(first.index_bytes==0,n!=0 && n!=5); std::mem::swap(&mut env.frame,&mut other);let (rebuilt,stats)=env.render(&palette);std::mem::swap(&mut env.frame,&mut other);
            retained.assert_same(&rebuilt,"retained slot vs rebuilt frame");assert!(stats.index_list_reused);assert_eq!(stats.index_bytes,0);
            let y=(355.*scale) as usize;let expected=(x*scale+0.5).floor() as usize;
            if expected>0 {assert_ne!(retained.at(expected-1,y),RED);}
            if expected<retained.w {assert_eq!(retained.at(expected,y),RED);}
            println!("scale={scale} x={x:.2} device_edge={expected} exact_pixels=true index_bytes={}",stats.index_bytes);
        }
    }
    // An overlap of two independently translucent quads is not a faded group.
    let quad=env.quads(&[(Rect::new(0.,0.,32.,32.),WHITE)]); let twice=env.quads(&[(Rect::new(0.,0.,32.,32.),WHITE),(Rect::new(8.,0.,32.,32.),WHITE)]);
    env.begin(48.,32.,1.,BLACK);let slot=env.frame.slot(Slot::new(Point::default(),Rect::default(),0.5));env.frame.draw(&twice,slot);let (pixels,_)=env.render(&palette);
    let single=pixels.at(2,2);let overlap=pixels.at(12,2);assert!((single.r as i32-128).abs()<=1);assert!((overlap.r as i32-192).abs()<=1);
    env.begin(48.,32.,1.,BLACK);let slot=env.frame.slot(Slot::new(Point::default(),Rect::default(),0.5));env.frame.draw(&quad,slot);let (group,_)=env.render(&palette);assert_eq!(group.at(12,2),single);
    println!("BGRA8Unorm stored channel: single={} per_draw_overlap={} group_oracle={}",single.r,overlap.r,group.at(12,2).r);
}
#[test]
fn dot_panel_build() {
    let env=env(1<<18,512).expect("Metal device");let (rows,tail,panel)=make_scene(&env,2.);let mut frame=Frame::new();let mut slot=fill(&mut frame,&rows,&tail,&panel,2.,400.,0);
    assert!(ev_gauge::alloc::installed());let mode=std::env::var("DOT_PANEL_MODE").unwrap_or_else(|_|"late".into());let rounds=std::env::var("DOT_PANEL_ROUNDS").ok().and_then(|v|v.parse().ok()).unwrap_or(1000usize);let batch=100usize;
    let mut samples=Vec::with_capacity(rounds);let before=ev_gauge::alloc::thread_counts();let mut phase=0usize;let mut rebuilds=0;
    for n in 0..rounds {let start=Instant::now();for j in 0..batch {let tick=n*batch+j;let x=400.+(tick%240) as f32;let revised=(tick/16)%2; if mode=="rebuild"||revised!=phase {slot=fill(&mut frame,&rows,&tail,&panel,2.,x,revised);rebuilds+=1;}else{*frame.slot_mut(slot)=panel_slot(x);}phase=revised;black_box(&frame);}samples.push(start.elapsed().as_nanos()/batch as u128);}
    let after=ev_gauge::alloc::thread_counts();samples.sort_unstable();let mut expected=Frame::new();fill(&mut expected,&rows,&tail,&panel,2.,400.+((rounds*batch-1)%240) as f32,phase);assert!(frame.same_draws(&expected));
    println!("mode={mode} frames={} rebuilt={rebuilds} p50_ns={} p95_ns={} p99_ns={} allocations={} bytes={} exact_last_frame=true",rounds*batch,samples[rounds/2],samples[rounds*95/100],samples[rounds*99/100],after.0-before.0,after.1-before.1);
}
