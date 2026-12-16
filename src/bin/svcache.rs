use std::path::PathBuf;

use wsi_rs::{
    build_svcache, build_svcache_tiles, default_svcache_path, CacheConfig, LevelIdx,
    PlaneSelection, SceneId, SeriesId, Slide, SlideOpenOptions, SvcacheTileSelection, TileLayout,
};

fn usage() -> &'static str {
    "usage:
  svcache build <slide-path> [--out <cache-path>]
  svcache build-window <slide-path> --size <width>x<height> [--level <n>] [--z <n>] [--origin <x>,<y> | --center <x>,<y>] [--margin-tiles <n>] [--out <cache-path>]"
}

/// The value that follows an option, or `missing` when the arguments end.
fn option_value<'a>(
    args: &mut impl Iterator<Item = &'a String>,
    missing: &str,
) -> Result<&'a str, String> {
    args.next()
        .map(String::as_str)
        .ok_or_else(|| missing.to_string())
}

/// Takes `value`, an argument no option claimed, as the slide path.
fn set_slide_path(slide_path: &mut Option<PathBuf>, value: &str) -> Result<(), String> {
    if value.starts_with('-') {
        return Err(format!("unknown option {value}"));
    }
    if slide_path.is_some() {
        return Err(format!("unexpected argument {value}"));
    }
    *slide_path = Some(PathBuf::from(value));
    Ok(())
}

fn build(args: &[String]) -> Result<(), String> {
    let mut slide_path: Option<PathBuf> = None;
    let mut out_path: Option<PathBuf> = None;
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--out" => {
                let value = option_value(&mut args, "--out requires a cache path")?;
                out_path = Some(PathBuf::from(value));
            }
            value => set_slide_path(&mut slide_path, value)?,
        }
    }

    let slide_path = slide_path.ok_or_else(|| usage().to_string())?;
    let out_path = out_path.unwrap_or_else(|| default_svcache_path(&slide_path));
    build_svcache(&slide_path, &out_path).map_err(|err| err.to_string())?;
    println!("{}", out_path.display());
    Ok(())
}

#[derive(Debug, Clone)]
struct WindowArgs {
    slide_path: PathBuf,
    out_path: Option<PathBuf>,
    level: u32,
    z: u32,
    size: (u64, u64),
    origin: Option<(u64, u64)>,
    center: Option<(u64, u64)>,
    margin_tiles: u64,
}

fn parse_unsigned<T: std::str::FromStr>(name: &str, value: &str) -> Result<T, String> {
    value
        .parse()
        .map_err(|_| format!("{name} must be a non-negative integer"))
}

fn parse_size(value: &str) -> Result<(u64, u64), String> {
    let (width, height) = value
        .split_once('x')
        .ok_or_else(|| "size must use <width>x<height>".to_string())?;
    let width: u64 = parse_unsigned("width", width)?;
    let height: u64 = parse_unsigned("height", height)?;
    if width == 0 || height == 0 {
        return Err("size dimensions must be > 0".into());
    }
    Ok((width, height))
}

fn parse_pair(value: &str, name: &str) -> Result<(u64, u64), String> {
    let (x, y) = value
        .split_once(',')
        .ok_or_else(|| format!("{name} must use <x>,<y>"))?;
    Ok((parse_unsigned("x", x)?, parse_unsigned("y", y)?))
}

fn parse_build_window_args(args: &[String]) -> Result<WindowArgs, String> {
    let mut slide_path: Option<PathBuf> = None;
    let mut out_path: Option<PathBuf> = None;
    let mut level = 0;
    let mut z = 0;
    let mut size = None;
    let mut origin = None;
    let mut center = None;
    let mut margin_tiles = 1;
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--out" => {
                let value = option_value(&mut args, "--out requires a cache path")?;
                out_path = Some(PathBuf::from(value));
            }
            "--level" => {
                let value = option_value(&mut args, "--level requires a value")?;
                level = parse_unsigned("--level", value)?;
            }
            "--z" => {
                let value = option_value(&mut args, "--z requires a value")?;
                z = parse_unsigned("--z", value)?;
            }
            "--size" | "--viewport" => {
                let value = option_value(&mut args, "--size requires <width>x<height>")?;
                size = Some(parse_size(value)?);
            }
            "--origin" => {
                let value = option_value(&mut args, "--origin requires <x>,<y>")?;
                origin = Some(parse_pair(value, "--origin")?);
            }
            "--center" => {
                let value = option_value(&mut args, "--center requires <x>,<y>")?;
                center = Some(parse_pair(value, "--center")?);
            }
            "--margin-tiles" => {
                let value = option_value(&mut args, "--margin-tiles requires a value")?;
                margin_tiles = parse_unsigned("--margin-tiles", value)?;
            }
            value => set_slide_path(&mut slide_path, value)?,
        }
    }

    if origin.is_some() && center.is_some() {
        return Err("--origin and --center are mutually exclusive".into());
    }

    Ok(WindowArgs {
        slide_path: slide_path.ok_or_else(|| usage().to_string())?,
        out_path,
        level,
        z,
        size: size.ok_or_else(|| "--size is required".to_string())?,
        origin,
        center,
        margin_tiles,
    })
}

fn cache_grid(level: &wsi_rs::Level) -> Result<(u32, u32, u64, u64), String> {
    // Levels without a stored regular grid are cached as 256 px display tiles.
    let display_grid =
        |width: u64, height: u64| (256, 256, width.div_ceil(256), height.div_ceil(256));
    match level.tile_layout {
        TileLayout::Regular {
            tile_width,
            tile_height,
            tiles_across,
            tiles_down,
        } => Ok((tile_width, tile_height, tiles_across, tiles_down)),
        TileLayout::WholeLevel { width, height, .. } => Ok(display_grid(width, height)),
        TileLayout::Irregular { .. } => Ok(display_grid(level.dimensions.0, level.dimensions.1)),
        _ => Err("unsupported future tile layout for svcache window selection".into()),
    }
}

fn window_origin(
    level_dimensions: (u64, u64),
    size: (u64, u64),
    origin: Option<(u64, u64)>,
    center: Option<(u64, u64)>,
) -> (u64, u64) {
    if let Some(origin) = origin {
        return origin;
    }
    if let Some((cx, cy)) = center {
        return (cx.saturating_sub(size.0 / 2), cy.saturating_sub(size.1 / 2));
    }
    (
        level_dimensions.0.saturating_sub(size.0) / 2,
        level_dimensions.1.saturating_sub(size.1) / 2,
    )
}

fn selections_for_window(
    slide: &Slide,
    args: &WindowArgs,
) -> Result<Vec<SvcacheTileSelection>, String> {
    let scene = slide
        .dataset()
        .scenes
        .first()
        .ok_or_else(|| "slide has no scenes".to_string())?;
    let series = scene
        .series
        .first()
        .ok_or_else(|| "slide has no series".to_string())?;
    let level = series
        .levels
        .get(args.level as usize)
        .ok_or_else(|| format!("slide has no level {}", args.level))?;
    let (tile_width, tile_height, tiles_across, tiles_down) = cache_grid(level)?;
    if tiles_across == 0 || tiles_down == 0 {
        return Err(format!("level {} has an empty tile grid", args.level));
    }

    let (origin_x, origin_y) = window_origin(level.dimensions, args.size, args.origin, args.center);
    let max_x = level.dimensions.0.saturating_sub(1);
    let max_y = level.dimensions.1.saturating_sub(1);
    let end_x = origin_x
        .saturating_add(args.size.0.saturating_sub(1))
        .min(max_x);
    let end_y = origin_y
        .saturating_add(args.size.1.saturating_sub(1))
        .min(max_y);
    let start_col = (origin_x / u64::from(tile_width)).saturating_sub(args.margin_tiles);
    let start_row = (origin_y / u64::from(tile_height)).saturating_sub(args.margin_tiles);
    let end_col = (end_x / u64::from(tile_width))
        .saturating_add(args.margin_tiles)
        .min(tiles_across - 1);
    let end_row = (end_y / u64::from(tile_height))
        .saturating_add(args.margin_tiles)
        .min(tiles_down - 1);
    if start_col > end_col || start_row > end_row {
        return Err(format!(
            "window at {origin_x},{origin_y} lies outside level {} ({}x{})",
            args.level, level.dimensions.0, level.dimensions.1
        ));
    }

    let mut selections =
        Vec::with_capacity(((end_col - start_col + 1) * (end_row - start_row + 1)) as usize);
    for row in start_row..=end_row {
        for col in start_col..=end_col {
            selections.push(
                SvcacheTileSelection::new(
                    SceneId::new(0),
                    SeriesId::new(0),
                    LevelIdx::new(args.level),
                    col as i64,
                    row as i64,
                )
                .with_plane(PlaneSelection::new(args.z, 0, 0)),
            );
        }
    }
    Ok(selections)
}

fn build_window(args: &[String]) -> Result<(), String> {
    let args = parse_build_window_args(args)?;
    let slide = Slide::open_with_options(
        &args.slide_path,
        SlideOpenOptions::default().with_cache_config(
            CacheConfig::deterministic().with_shared_tile_bytes(64 * 1024 * 1024),
        ),
    )
    .map_err(|err| format!("open {}: {err}", args.slide_path.display()))?;
    let selections = selections_for_window(&slide, &args)?;
    let out_path = args
        .out_path
        .clone()
        .unwrap_or_else(|| default_svcache_path(&args.slide_path));
    let written = build_svcache_tiles(&args.slide_path, &out_path, &selections)
        .map_err(|err| err.to_string())?;
    println!("{} ({written} tiles)", out_path.display());
    Ok(())
}

fn dispatch(mut args: Vec<String>) -> Result<(), String> {
    if args.is_empty() {
        return Err(usage().to_string());
    }
    let command = args.remove(0);
    match command.as_str() {
        "build" => build(&args),
        "build-window" => build_window(&args),
        "--help" | "-h" => {
            println!("{}", usage());
            Ok(())
        }
        other => Err(format!("unknown command {other}\n{}", usage())),
    }
}

fn run() -> Result<(), String> {
    dispatch(std::env::args().skip(1).collect())
}

fn main() {
    if let Err(err) = run() {
        eprintln!("{err}");
        std::process::exit(2);
    }
}

#[cfg(test)]
#[path = "svcache/tests.rs"]
mod tests;
