use std::path::Path;

pub fn write_isf_stream(path: &Path) {
    use oadec_synth::signal::noise;
    use oadec_synth::{Above, Coding, Family, Layout, Sixteen, UnitPlan, write};
    let objects = 6;
    let mut layout = Layout::new(Family::TrueHd, 48_000, 2);
    layout.above = vec![Above::new(4), Above::new(2), Above::objects(objects)];
    layout.sixteen = Some(Sixteen {
        channel_count: None,
        content_description: 0b111,
        lfe_only: false,
        assignment: 0b00_0000_0110,
        isf: 2,
        dynamic_object_count: 1,
    });
    let units = 16;
    let per_unit = layout.samples_per_unit();
    let pcm: Vec<Vec<i32>> = (0..8 + objects)
        .map(|ch| noise(units * per_unit, 14, 100 + ch as u64))
        .collect();
    let plain = |n: usize| vec![Coding::default(); n];
    let plan = UnitPlan::uniform(&[per_unit], &plain(2))
        .over(UnitPlan::uniform(&[per_unit], &plain(4)))
        .over(UnitPlan::uniform(&[per_unit], &plain(2)))
        .over(UnitPlan::uniform(&[per_unit], &plain(objects)));
    let stream = write(&layout, &vec![plan; units], &pcm).expect("the ISF stream");
    std::fs::write(path, &stream.bytes).unwrap();
}
