//! Where the computer is, as the user says in Settings: a city, or coordinates. LoOS has no GPS and does not guess.
use alloc::string::{String, ToString};
use alloc::vec::Vec;

/// A place in millionths of a degree, north and east, and how far off it may be in metres.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Place {
    pub name: String,
    pub lat: i32,
    pub lon: i32,
    pub accuracy: u32,
}

/// Name, and hundredths of a degree north and east.
type City = (&'static str, i16, i16);
/// Biggest cities, capitals, and some more where they are far apart.
const CITIES: &[City] = &[
    ("Abidjan, Ivory Coast", 532, -402), ("Abu Dhabi, United Arab Emirates", 2445, 5438), ("Accra, Ghana", 560, -19), ("Addis Ababa, Ethiopia", 902, 3875),
    ("Algiers, Algeria", 3675, 306), ("Amsterdam, Netherlands", 5237, 490), ("Ankara, Turkey", 3993, 3286), ("Astana, Kazakhstan", 5117, 7143), ("Athens, Greece", 3798, 2373),
    ("Atlanta, United States", 3375, -8439), ("Auckland, New Zealand", -3685, 17476), ("Baghdad, Iraq", 3331, 4437), ("Baku, Azerbaijan", 4041, 4987), ("Bangkok, Thailand", 1376, 10050),
    ("Barcelona, Spain", 4139, 217), ("Basel, Switzerland", 4756, 759), ("Beijing, China", 3990, 11641), ("Beirut, Lebanon", 3389, 3550), ("Belgrade, Serbia", 4479, 2045),
    ("Bengaluru, India", 1297, 7759), ("Berlin, Germany", 5252, 1340), ("Bern, Switzerland", 4695, 745), ("Bogotá, Colombia", 471, -7407), ("Boston, United States", 4236, -7106),
    ("Bratislava, Slovakia", 4815, 1711), ("Brisbane, Australia", -2747, 15303), ("Brussels, Belgium", 5085, 435), ("Bucharest, Romania", 4443, 2610), ("Budapest, Hungary", 4750, 1904),
    ("Buenos Aires, Argentina", -3460, -5838), ("Cairo, Egypt", 3004, 3124), ("Cape Town, South Africa", -3392, 1842), ("Caracas, Venezuela", 1048, -6690), ("Casablanca, Morocco", 3357, -759),
    ("Chennai, India", 1308, 8027), ("Chicago, United States", 4188, -8763), ("Cologne, Germany", 5094, 696), ("Copenhagen, Denmark", 5568, 1257), ("Dakar, Senegal", 1472, -1747),
    ("Dallas, United States", 3278, -9680), ("Damascus, Syria", 3351, 3628), ("Dar es Salaam, Tanzania", -679, 3921), ("Delhi, India", 2861, 7721), ("Denver, United States", 3974, -10499),
    ("Dhaka, Bangladesh", 2381, 9041), ("Dubai, United Arab Emirates", 2520, 5527), ("Dublin, Ireland", 5335, -626), ("Edinburgh, United Kingdom", 5595, -319), ("Frankfurt, Germany", 5011, 868),
    ("Geneva, Switzerland", 4620, 614), ("Hamburg, Germany", 5355, 999), ("Hanoi, Vietnam", 2103, 10585), ("Havana, Cuba", 2311, -8237), ("Helsinki, Finland", 6017, 2494),
    ("Ho Chi Minh City, Vietnam", 1082, 10663), ("Hong Kong, China", 2232, 11417), ("Honolulu, United States", 2131, -15786), ("Houston, United States", 2976, -9537), ("Istanbul, Turkey", 4101, 2898),
    ("Jakarta, Indonesia", -621, 10685), ("Jerusalem, Israel", 3177, 3521), ("Johannesburg, South Africa", -2620, 2805), ("Kabul, Afghanistan", 3456, 6921), ("Karachi, Pakistan", 2486, 6701),
    ("Kathmandu, Nepal", 2772, 8532), ("Kinshasa, DR Congo", -444, 1527), ("Kolkata, India", 2257, 8836), ("Kuala Lumpur, Malaysia", 314, 10169), ("Kyiv, Ukraine", 5045, 3052),
    ("Lagos, Nigeria", 652, 338), ("Lausanne, Switzerland", 4652, 663), ("Lima, Peru", -1205, -7704), ("Lisbon, Portugal", 3872, -914), ("Ljubljana, Slovenia", 4606, 1451),
    ("London, United Kingdom", 5151, -13), ("Los Angeles, United States", 3405, -11824), ("Lucerne, Switzerland", 4705, 831), ("Lugano, Switzerland", 4600, 895), ("Luxembourg, Luxembourg", 4961, 613),
    ("Lyon, France", 4576, 484), ("Madrid, Spain", 4042, -370), ("Manila, Philippines", 1460, 12098), ("Marseille, France", 4330, 537), ("Melbourne, Australia", -3781, 14496),
    ("Mexico City, Mexico", 1943, -9913), ("Miami, United States", 2576, -8019), ("Milan, Italy", 4546, 919), ("Minsk, Belarus", 5390, 2756), ("Montevideo, Uruguay", -3490, -5616),
    ("Montréal, Canada", 4550, -7357), ("Moscow, Russia", 5576, 3762), ("Mumbai, India", 1908, 7288), ("Munich, Germany", 4814, 1158), ("Nairobi, Kenya", -129, 3682),
    ("New York, United States", 4071, -7401), ("Osaka, Japan", 3469, 13550), ("Oslo, Norway", 5991, 1075), ("Ottawa, Canada", 4542, -7570), ("Paris, France", 4886, 235),
    ("Perth, Australia", -3195, 11586), ("Prague, Czechia", 5008, 1444), ("Quito, Ecuador", -18, -7847), ("Reykjavík, Iceland", 6415, -2194), ("Riga, Latvia", 5695, 2411),
    ("Rio de Janeiro, Brazil", -2291, -4317), ("Riyadh, Saudi Arabia", 2471, 4668), ("Rome, Italy", 4190, 1250), ("San Francisco, United States", 3777, -12242), ("Santiago, Chile", -3345, -7067),
    ("São Paulo, Brazil", -2355, -4663), ("Sarajevo, Bosnia and Herzegovina", 4386, 1841), ("Seattle, United States", 4761, -12233), ("Seoul, South Korea", 3757, 12698), ("Shanghai, China", 3123, 12147),
    ("Singapore, Singapore", 135, 10382), ("Skopje, North Macedonia", 4200, 2143), ("Sofia, Bulgaria", 4270, 2332), ("St. Gallen, Switzerland", 4742, 937), ("Stockholm, Sweden", 5933, 1807),
    ("Sydney, Australia", -3387, 15121), ("Taipei, Taiwan", 2503, 12157), ("Tallinn, Estonia", 5944, 2475), ("Tashkent, Uzbekistan", 4130, 6924), ("Tbilisi, Georgia", 4172, 4479),
    ("Tehran, Iran", 3569, 5139), ("Tel Aviv, Israel", 3209, 3478), ("Tirana, Albania", 4133, 1982), ("Tokyo, Japan", 3568, 13969), ("Toronto, Canada", 4365, -7938), ("Tunis, Tunisia", 3681, 1018),
    ("Vancouver, Canada", 4928, -12312), ("Vienna, Austria", 4821, 1637), ("Vilnius, Lithuania", 5469, 2528), ("Warsaw, Poland", 5223, 2101), ("Washington, United States", 3891, -7704),
    ("Wellington, New Zealand", -4129, 17478), ("Zagreb, Croatia", 4581, 1598), ("Zürich, Switzerland", 4738, 854),
];

/// Lower case, without accents.
fn plain(s: &str) -> String {
    s.chars().flat_map(char::to_lowercase).map(|c| match c { 'á' | 'ã' | 'à' | 'ä' => 'a', 'é' | 'è' => 'e', 'í' => 'i', 'ó' | 'ö' => 'o', 'ü' | 'ú' => 'u', c => c }).collect()
}

/// Up to `n` cities that fit what was typed: those that begin with it first.
pub fn search(text: &str, n: usize) -> Vec<&'static str> {
    let t = plain(text.trim());
    if t.is_empty() {
        return Vec::new();
    }
    let mut v: Vec<_> = CITIES.iter().filter_map(|c| Some((plain(c.0).find(&t)?.min(1), c.0))).collect();
    v.sort_by_key(|c| c.0);
    v.into_iter().map(|c| c.1).take(n).collect()
}

/// A number of degrees in millionths.
fn degrees(s: &str, most: i32) -> Option<i32> {
    let s = s.trim();
    let (minus, s) = s.strip_prefix('-').map_or((false, s), |s| (true, s));
    let (whole, part) = s.split_once('.').unwrap_or((s, ""));
    if whole.is_empty() || whole.len() > 3 || !whole.bytes().chain(part.bytes()).all(|c| c.is_ascii_digit()) {
        return None;
    }
    let v = (0..6).fold(whole.parse::<i32>().ok()?, |v, i| v * 10 + part.as_bytes().get(i).map_or(0, |c| i32::from(c - b'0')));
    (v <= most * 1_000_000).then_some(if minus { -v } else { v })
}

/// What `location.place` says: one of the cities, or `47.38, 8.54`.
pub fn of(text: &str) -> Option<Place> {
    if let Some(c) = CITIES.iter().find(|c| c.0 == text) {
        return Some(Place { name: c.0.to_string(), lat: i32::from(c.1) * 10_000, lon: i32::from(c.2) * 10_000, accuracy: 10_000 });
    }
    let (lat, lon) = text.split_once(',')?;
    Some(Place { name: String::new(), lat: degrees(lat, 90)?, lon: degrees(lon, 180)?, accuracy: 100 })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_cities_and_reads_coordinates() {
        assert_eq!(search("zur", 4), ["Zürich, Switzerland"]);
        assert_eq!(search("BER", 2), ["Berlin, Germany", "Bern, Switzerland"]);
        assert_eq!(search("switzerland", 3).len(), 3);
        assert!(search(" ", 4).is_empty() && search("nowhere", 4).is_empty());
        assert_eq!(of("Zürich, Switzerland").map(|p| (p.lat, p.lon)), Some((47_380_000, 8_540_000)));
        assert_eq!(of("47.376887, -8.5").map(|p| (p.lat, p.lon, p.accuracy)), Some((47_376_887, -8_500_000, 100)));
        for bad in ["", "Zür", "91, 0", "0, 180.1", "1,2,3", "a, b", "--1, 0", "1e3, 0"] {
            assert_eq!(of(bad), None, "{bad}");
        }
    }

    #[test]
    fn every_city_is_a_setting_that_can_be_kept() {
        let key = crate::config::find("location.place").unwrap();
        for c in CITIES {
            assert!(crate::config::check(key, c.0).is_ok() && c.1.abs() <= 9000 && c.2.abs() <= 18000, "{}", c.0);
        }
    }
}
