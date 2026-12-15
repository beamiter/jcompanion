//! Two local landscapes. Their motion is sampled in integer cells
//! from the performance clock, including after a seek or a grid switch.
use super::{atlas, Actor, Pose, Size, Stage};

impl Stage {
    pub(super) fn moon_boat(&mut self, t: u64, full: bool) -> (Pose, isize, isize) {
        let small = self.size == Size::Compact;
        let width = self.size.dimensions().0 as isize;
        let moon = width - if small { 10 } else { 15 };
        let crescent: &[&str] = if small {
            &[" .-''.", "/  .'", "| (  .", r"\  '-'", " '--'"]
        } else {
            &[
                "   .-''''-.",
                " .'    .-'",
                "/    .'",
                "|   (      .",
                r"\    '.  .'",
                " '.    '' /",
                "   '-..-'",
            ]
        };
        for (y, row) in crescent.iter().enumerate() {
            self.text(moon, 1 + y as isize, row);
        }
        let phase = t as isize;
        for (x, y) in [(2, 4), (8, 2), (13, 7), (width / 2, 1), (moon - 3, 5)] {
            self.dim(x, y, if (x + phase) % 4 == 0 { "+" } else { "." });
        }
        if small {
            self.dim(1, 12, r"   /\");
            self.dim(1, 13, r"__/  \___");
        } else {
            self.dim(2, 14, r"   /\        /\");
            self.dim(2, 15, r"  /  \  /\  /  \_/\");
            self.dim(2, 16, r"_/    \/  \/       \____");
            self.dim(51, 16, r"      /\    /\");
            self.dim(51, 17, r"_____/  \__/  \___");
            self.dim(6, 18, "~~   ~~~~~");
            self.dim(12, 10, "v     v");
            self.dim(15, 9, "v");
            self.dim(29, 5, ".");
            self.dim(41, 8, "+");
            self.dim(48, 10, ".");
        }
        // A shooting star crosses the sky just once. In Calm only its
        // brightness changes. The lantern and water stay in place.
        if !full || t < 22 {
            let x = if full {
                5 + (moon - 10) * phase / 21
            } else {
                width * 2 / 5
            };
            let y = if full { 2 + phase / 7 } else { 3 };
            self.dim(x - 4, y - 1, ". .");
            self.text(x - 2, y, if t & 1 == 0 { "-=*" } else { "--+" });
        }

        // The hull, hanging lantern and actor share one deck and bob.
        // The compact actor travels one third as far as on the wide stage.
        let travel = if full { phase / 2 - 10 } else { 0 };
        let bob = isize::from(full && (4..10).contains(&(t % 12)));
        let center = width / 2 + if small { travel / 3 } else { travel };
        let deck = if small { 16 } else { 20 } - bob;
        let half = if small { 17 } else { 21 };
        let left = center - half;
        let right = center + half;
        let water = if small { 17 } else { 22 };
        for x in (1..width - 3).step_by(5) {
            self.dim(x, water, if (x + phase) % 3 == 0 { "~.~" } else { "~~ " });
        }
        if small {
            self.dim(3, 19, "~~    ~~~      ~~");
            self.text(moon, 19, if t & 1 == 0 { "~ -~" } else { "~- ~" });
        } else {
            self.dim(3, 24, "~~       ~~~      ~     ~~~         ~~~");
            self.dim(18, 25, "~~    ~              ~~~");
            self.text(moon, 24, if t & 1 == 0 { "~ -==-. ~" } else { "~- .==- ~" });
            self.text(moon + 2, 25, "~ - ~");
        }
        // Mask the water inside the hull before adding its two raised ends.
        for x in left..=right {
            self.text(x, deck, "_");
            self.dim(x, deck + 1, " ");
        }
        self.text(left, deck, r"\'-.");
        self.text(right - 3, deck, ".-'/");
        self.text(left + 1, deck + 1, r"\");
        self.text(right - 1, deck + 1, "/");
        for x in (left + 4..right - 2).step_by(4) {
            self.dim(x, deck + 1, "o");
        }
        if small {
            self.text(center - 15, deck + 2, "'-._________________________.-'");
        } else {
            self.text(
                left + 2,
                deck + 2,
                "'-._________________________________.-'",
            );
        }
        let post = right;
        let top = deck - if small { 5 } else { 7 };
        for y in top..deck {
            self.dim(post, y, "|");
        }
        self.text(post - 3, top, ".--+");
        self.text(post - 4, top + 1, ".^.");
        self.text(post - 4, top + 2, if t & 1 == 0 { "|*|" } else { "|+|" });
        self.text(post - 4, top + 3, "'-'");
        (Pose::Sit, travel, 19 - bob)
    }

    pub(super) fn snow_day(&mut self, t: u64, full: bool) -> (Pose, isize, isize) {
        let small = self.size == Size::Compact;
        let width = self.size.dimensions().0 as isize;
        let ground = if small { 18 } else { 22 };
        // Offset the flakes across uneven lanes. The back layer moves at
        // half speed. In Calm the flakes shimmer without translating.
        for i in 0..if small { 18 } else { 32 } {
            let step = if full { t as isize / (1 + i % 2) } else { 0 };
            let y = 1 + (i * 5 + step) % (ground - 1);
            let drift = (3 - (step + i) % 7).abs();
            let x = 1 + (i * 17 + i * i / 3) % (width - 5) + drift;
            if i % 3 == 0 {
                self.text(x, y, if (i + t as isize) % 4 == 0 { "*" } else { "+" });
            } else {
                self.dim(x, y, ".");
            }
        }
        let pine: &[&str] = if small {
            &["   ^", "  /_\\", " /___\\", "/_____\\", "   |"]
        } else {
            &[
                "     ^",
                "    /_\\",
                "   /   \\",
                "  /_____\\",
                "   /   \\",
                "  /     \\",
                " /_______\\",
                "/_________\\",
                "    | |",
            ]
        };
        let cottage: &[&str] = if small {
            &["  /\\_|", " /  \\|", "/____\\", "| [] |", "|____|"]
        } else {
            &[
                "       /\\   _",
                "      /  \\ | |",
                "     /    \\| |",
                "    /  ()  \\ |",
                "   /________\\|",
                "  /__________\\",
                "  | [] __ [] |",
                "  |    |o|   |",
                "  |____|_|___|",
            ]
        };
        let house = width - if small { 8 } else { 18 };
        let roof = ground - cottage.len() as isize;
        let chimney = house + if small { 5 } else { 13 };
        for y in 1..=4 {
            let bend = (y + if full { t as isize / 2 } else { 0 }) % 4;
            self.dim(chimney - y / 2, roof - y, if bend < 2 { "(" } else { ")" });
        }
        for (i, row) in pine.iter().enumerate() {
            self.dim(1, ground - pine.len() as isize + i as isize, row);
        }
        for (i, row) in cottage.iter().enumerate() {
            self.dim(house, roof + i as isize, row);
        }
        if small {
            self.text(house + 2, ground - 2, "[]");
        } else {
            self.text(house + 4, ground - 3, "[]");
            self.text(house + 10, ground - 3, "[]");
            self.dim(13, 18, r"  /\");
            self.dim(13, 19, r" /__\");
            self.dim(13, 20, r"/____\");
            self.dim(13, 21, "  ||");
            self.dim(4, 24, "'-.________.-'              '-.__________.-'");
            self.dim(52, 23, "o   o   o");
            self.dim(50, 24, "o   o   o");
        }
        for x in 1..width - 1 {
            self.text(x, ground, if x % 11 == 0 { "." } else { "_" });
        }
        self.text(
            if small { 4 } else { 6 },
            ground - pine.len() as isize,
            if t & 1 == 0 { "*" } else { "+" },
        );
        (Pose::Sit, 0, 21)
    }

    /// Land on the current skin's head, including the antenna or crown.
    /// The flake shrinks to a single cell before it reaches the outline.
    pub(super) fn snowflake(&mut self, actor: &Actor, dx: isize, feet: isize, t: u64, full: bool) {
        let Some(head) = actor.rows.last() else {
            return;
        };
        let left = (self.size.dimensions().0 - atlas::WIDTH) as isize / 2 + dx;
        let center = left + (head.left + head.len / 2) as isize;
        let target = feet - head.above_feet as isize - 1;
        if full && t >= 27 {
            if t < 35 {
                let age = (t - 27) as isize;
                for side in [-1, 1] {
                    self.text(
                        center + side * (age + 1),
                        target - 1 - age / 3,
                        if age < 3 { "+" } else { "." },
                    );
                }
            }
            return;
        }
        let drift = [0, 1, 2, 2, 1, 0, -1, -2, -2, -1, 0, 0];
        let x = center
            + if full && t < 24 {
                drift[t as usize % drift.len()]
            } else {
                0
            };
        let y = if full {
            2 + (target - 2) * t.min(24) as isize / 24
        } else {
            target - 3
        };
        if y + 1 < target {
            self.text(x - 1, y - 1, r"\|/");
            self.text(x - 2, y, if t & 1 == 0 { "--*--" } else { "- * -" });
            self.text(x - 1, y + 1, r"/|\");
        } else {
            self.text(x, y, "*");
        }
    }
}
