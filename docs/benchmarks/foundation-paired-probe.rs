use std::{hint::black_box, time::Instant};
use zen2top_platform::{core::{csv_parser::{parse_report_core_csv, parse_report_l3_csv, CsvSampleOptions},config::Zen2Config,metrics::compute_core_metrics,packs::PresetId},symbols::{ModuleSymbols,RuntimeFunction,SymbolRange,SymbolResolver,TieredSymbolResolver}};
fn time(name:&str, n:usize, mut f:impl FnMut(usize)->u64) {
    let mut sum=0u64;
    for i in 0..(n/20).max(1) {sum=sum.wrapping_add(black_box(f(i)));}
    black_box(sum);
    let t=Instant::now();
    sum=0;
    for i in 0..n {sum=sum.wrapping_add(black_box(f(black_box(i))));}
    println!("{name},{n},{:.3},{sum}",t.elapsed().as_nanos() as f64/n as f64);
}
fn main(){
    let mut csv=String::from("cpu,inst,aperf,mperf,ret_uops,dc_dem_l3,dc_dem_dram,dc_hwpf_l3,dc_hwpf_dram,l1_dc_miss,l2_dc_miss,l1_ic_miss,l2_ic_miss,l2_pf_l3,l2_pf_dram,branches,branch_miss,l1_itlb_hit,l1_itlb_miss_l2_hit,l2_itlb_miss,l1_dtlb_miss_l2_hit,l2_dtlb_miss,dc_cross_ccx,locks_serial,dec_uops,oc_uops,stlf_interlock,misal_access\n");
    for i in 0..12 {csv.push_str(&format!("{i},{},2000000000,1900000000,3500000000,8000000,3000000,2000000,1000000,40000000,9000000,8000000,2000000,3000000,500000,400000000,12000000,500000000,100000,10000,200000,100000,500000,20000,900000000,2000000000,1500000,800000\n",4000000000u64+i*10000000));}
    let opts=CsvSampleOptions::default();
    let l3csv="ccx,l3_access,l3_miss,l3_lat,l3_mtype\n0,100000,20000,300000,20000\n1,120000,24000,360000,24000\n";
    let p=parse_report_core_csv(&csv,&opts).unwrap();
    let l3=parse_report_l3_csv(l3csv,4.0).unwrap();
    let cfg=Zen2Config::default();
    let packs=PresetId::KitchenSink.packs();
    assert_eq!(p.per_cpu.len(),12);
    assert_eq!(p.total.counters.inst,48_660_000_000.0);
    assert_eq!(l3.total.lat_cyc,240.0);
    let mut resolver=TieredSymbolResolver::new();
    resolver.register_module(ModuleSymbols {
        name:"client.dll".into(),base_addr:0x10000000,size_bytes:0x1000000,pdb_loaded:true,
        pdb_symbols:(0..4096).map(|i| SymbolRange{rva_start:0x1000+i*128,rva_end:0x1000+i*128+96,name:format!("func_{i:05}"),signature:None,file:Some("src/hot.cpp".into()),line:Some(42)}).collect(),
        pdata:(0..20000).map(|i| RuntimeFunction{begin_address:0x200000+i*128,end_address:0x200000+i*128+96}).collect(),
        ..Default::default()
    });
    time("core_csv_12x27",5000,|_| {let r=parse_report_core_csv(black_box(&csv),black_box(&opts)).unwrap();black_box(&r);r.total.counters.inst as u64});
    time("l3_csv_2x4",100000,|_| {let r=parse_report_l3_csv(black_box(l3csv),black_box(4.0)).unwrap();black_box(&r);r.total.l3_access as u64});
    time("metrics_full",400000,|_| {let m=compute_core_metrics(black_box(&p.total.counters),black_box(&cfg),black_box(packs),Some(black_box(&l3.total)),black_box(1.0));black_box(&m);((m.throughput.ipc+m.retiring.pct+m.cpi_stack.modeled_cpi)*1e6).round() as u64});
    time("symbol_pdb",300000,|i| {let r=resolver.resolve(black_box("CLIENT.DLL"),0x1000+((i*4051)%4096) as u32*128+32);black_box(&r);r.fn_start_rva as u64});
    time("symbol_pdata",300000,|i| {let r=resolver.resolve(black_box("CLIENT.DLL"),0x200000+((i*7919)%20000) as u32*128+32);black_box(&r);r.fn_start_rva as u64});
}
