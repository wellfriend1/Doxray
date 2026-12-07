use fontdone::error::FontError;
use fontdone::tt::hinter::{HintScale, NativeHintMode, exec::ExecContext, zone::GlyphZone};

fn context() -> ExecContext {
    let scale = HintScale {
        x_scale: 65536,
        y_scale: 65536,
        tt_scale: 65536,
        ppem: 64,
        x_ratio: 65536,
        y_ratio: 65536,
        point_size: 4096,
        storage_size: 1,
        max_function_defs: 1,
        max_instruction_defs: 1,
        max_stack_elements: 32,
        num_glyphs: 1,
        twilight_points: 4,
        is_composite: false,
        reset_vectors_at_glyph_entry: false,
        metrics_legacy_phantoms: false,
        pedantic_hinting: true,
        native_hint_mode: NativeHintMode::Normal,
        phantom_x_override: None,
        interpreter_version: 40,
    };
    ExecContext::new(&[], &[], &scale).unwrap()
}
fn zone() -> GlyphZone {
    GlyphZone {
        cur_x: vec![0; 4],
        cur_y: vec![0; 4],
        org_x: vec![0; 4],
        org_y: vec![0; 4],
        orus_x: vec![0; 4],
        orus_y: vec![0; 4],
        tags: vec![0; 4],
        contours: vec![3],
        n_points: 4,
        n_contours: 1,
        first_point: 0,
    }
}
fn run(ctx: &mut ExecContext, z: &mut GlyphZone, program: &[u8]) -> Result<(), FontError> {
    ctx.set_glyph_program(program);
    ctx.run_program(z)
}

// Reference invariants: pinned FreeType ttinterp.c Ins_SDPVTL/Ins_SxVTL.
#[test]
fn dual_and_current_projection_resolve_distinct_coordinates_and_zones() {
    let mut ctx = context();
    let mut z = zone();
    z.org_x[0] = 128;
    z.cur_y[0] = 128;
    run(&mut ctx, &mut z, &[0xb1, 0, 1, 0x86]).unwrap();
    assert_eq!(ctx.gs.dual_proj_vector, (16384, 0));
    assert_eq!(ctx.gs.proj_vector, (0, 16384));
    ctx.gs.zp1 = 0;
    ctx.twilight.org_y[0] = 128;
    ctx.twilight.cur_x[0] = 128;
    run(&mut ctx, &mut z, &[0xb1, 0, 1, 0x86]).unwrap();
    assert_eq!(ctx.gs.dual_proj_vector, (0, 16384));
    assert_eq!(ctx.gs.proj_vector, (16384, 0));
    ctx.gs.zp1 = 1;
    z.cur_x[0] = 128;
    z.cur_y[0] = 0;
    run(&mut ctx, &mut z, &[0xb1, 0, 1, 0x06, 0xb1, 0, 1, 0x08]).unwrap();
    assert_eq!(ctx.gs.proj_vector, (16384, 0));
    assert_eq!(ctx.gs.freedom_vector, (16384, 0));
}

// Reference invariants: curve-tag changes preserve touch flags and reset GS.loop.
#[test]
fn curve_point_and_range_flips_preserve_touch_flags() {
    let mut ctx = context();
    let mut z = zone();
    z.tags = vec![5, 2, 0, 4];
    run(&mut ctx, &mut z, &[0xb1, 0, 2, 0x81]).unwrap();
    assert_eq!(z.tags, [5, 6, 4, 4]);
    run(
        &mut ctx,
        &mut z,
        &[0xb1, 1, 2, 0x82, 0xb0, 2, 0x17, 0xb1, 0, 3, 0x80],
    )
    .unwrap();
    assert_eq!(z.tags, [1, 2, 0, 0]);
    assert_eq!(ctx.gs.loop_counter, 1);
    ctx.backward_compatibility = 7;
    run(&mut ctx, &mut z, &[0xb1, 0, 3, 0x81, 0xb0, 0, 0x80]).unwrap();
    assert_eq!(z.tags, [1, 2, 0, 0]);
    assert!(ctx.stack.is_empty());
}

#[test]
fn invalid_references_and_dynamic_stack_underflow_are_typed_errors() {
    for opcode in [0x06, 0x08, 0x86, 0x81, 0x82] {
        let mut ctx = context();
        let mut z = zone();
        assert!(matches!(
            run(&mut ctx, &mut z, &[0xb1, 0, 4, opcode]),
            Err(FontError::InvalidReference)
        ));
    }
    let mut ctx = context();
    let mut z = zone();
    assert!(matches!(
        run(&mut ctx, &mut z, &[0xb1, 0, 1, 0xb0, 3, 0x17, 0x80]),
        Err(FontError::BytecodeTooFewArguments)
    ));
    assert_eq!(ctx.gs.loop_counter, 1);
    assert!(matches!(
        run(&mut ctx, &mut z, &[0xb0, 4, 0x80]),
        Err(FontError::InvalidReference)
    ));
}

#[test]
fn loop_counts_follow_original_signed_check_and_16_bit_cap() {
    let mut ctx = context();
    let mut z = zone();
    assert!(matches!(
        run(&mut ctx, &mut z, &[0xb8, 255, 255, 0x17]),
        Err(FontError::BytecodeBadArgument)
    ));
    run(
        &mut ctx,
        &mut z,
        &[0xb8, 127, 255, 0xb8, 127, 255, 0x60, 0xb0, 2, 0x60, 0x17],
    )
    .unwrap();
    assert_eq!(ctx.gs.loop_counter, 65535);
}
