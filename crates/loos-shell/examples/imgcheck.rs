// temporary: decode a file and compare with ImageMagick's RGB decode passed as second arg
fn main() {
    let a: Vec<String> = std::env::args().collect();
    let t = std::time::Instant::now();
    let img = loos_shell::image::decode(&std::fs::read(&a[1]).unwrap());
    let ms = t.elapsed().as_millis();
    match img {
        Err(e) => println!("{}: ERR {e}", a[1]),
        Ok(img) => {
            let want = std::fs::read(&a[2]).unwrap();
            let (mut worst, mut sum) = (0i64, 0i64);
            for (p, w) in img.px.iter().zip(want.chunks_exact(3)) {
                for (k, s) in [16u32, 8, 0].iter().enumerate() {
                    let d = (((p >> s) & 255) as i64 - w[k] as i64).abs();
                    worst = worst.max(d);
                    sum += d;
                }
            }
            println!("{}: {}x{} in {ms} ms, max err {worst}, mean err {:.2}, sizes {} {}", a[1], img.w, img.h, sum as f64 / (img.px.len() * 3) as f64, img.px.len() * 3, want.len());
        }
    }
}
