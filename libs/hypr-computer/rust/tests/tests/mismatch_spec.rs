//! #196: the comparison behind the mismatch check, `tools::differing` and
//! `tools::looks_same`: the reference's 60×60 centre against the crop, best
//! of every shift up to 2 px, a pixel differing if any RGB channel does,
//! matching at 144 differing pixels or fewer. Written from the spec alone;
//! spec196/ says what interface it assumes, and holds pairs from the
//! prototype's corpus.
#![forbid(unsafe_code)]

#[path = "../spec196/mod.rs"]
mod spec196;

use spec196::{
    CENTRE_PIXELS, CORPUS, Class, MARGIN, MOST_DIFFERING, SIDE, corpus_pair, noise, plain, window,
};
use tools::{differing, looks_same};

/// A textured 64×64 reference, cut from a larger textured image.
fn textured(seed: u64) -> Vec<u8> {
    window(&noise(seed, 80, 80), 80, 8, 8)
}

/// `image` with the first `n` pixels of its centre, in reading order but
/// spread out (every third), given another blue.
fn with_changed(image: &[u8], n: usize) -> Vec<u8> {
    let mut image = image.to_vec();
    let centre = (MARGIN..MARGIN + 60).flat_map(|y| (MARGIN..MARGIN + 60).map(move |x| (x, y)));
    for (x, y) in centre.step_by(3).take(n) {
        let at = (y * SIDE + x) * 4;
        image[at + 2] = image[at + 2].wrapping_add(1);
    }
    image
}

#[test]
fn identical_images_match() {
    for seed in [1, 2, 3] {
        let image = textured(seed);
        assert_eq!(differing(&image, &image), 0);
        assert!(looks_same(&image, &image));
    }
    let flat = plain([10, 20, 30]);
    assert_eq!(differing(&flat, &flat), 0);
    assert!(looks_same(&flat, &flat));
}

#[test]
fn a_one_pixel_shift_matches() {
    let big = noise(7, 80, 80);
    let reference = window(&big, 80, 8, 8);
    for (left, top) in [(9, 8), (7, 8), (8, 9), (8, 7), (9, 9), (7, 7)] {
        let crop = window(&big, 80, left, top);
        assert_eq!(differing(&reference, &crop), 0, "shift to {left}, {top}");
        assert!(looks_same(&reference, &crop));
    }
}

#[test]
fn a_two_pixel_shift_matches_and_three_does_not() {
    let big = noise(8, 80, 80);
    let reference = window(&big, 80, 8, 8);
    for (left, top) in [(10, 8), (6, 8), (8, 10), (8, 6), (10, 10), (6, 6), (10, 6)] {
        let crop = window(&big, 80, left, top);
        assert_eq!(differing(&reference, &crop), 0, "shift to {left}, {top}");
    }
    for (left, top) in [(11, 8), (5, 8), (8, 11), (8, 5)] {
        let crop = window(&big, 80, left, top);
        assert!(
            differing(&reference, &crop) > CENTRE_PIXELS * 9 / 10,
            "shift to {left}, {top}"
        );
        assert!(!looks_same(&reference, &crop));
    }
}

#[test]
fn one_forty_four_changed_pixels_match_and_one_forty_five_differ() {
    let reference = textured(11);
    for n in [1, 100, MOST_DIFFERING - 1, MOST_DIFFERING] {
        let crop = with_changed(&reference, n);
        assert_eq!(differing(&reference, &crop), n);
        assert!(looks_same(&reference, &crop), "{n} changed");
    }
    for n in [MOST_DIFFERING + 1, MOST_DIFFERING + 2, 1000] {
        let crop = with_changed(&reference, n);
        assert_eq!(differing(&reference, &crop), n);
        assert!(!looks_same(&reference, &crop), "{n} changed");
    }
}

#[test]
fn the_count_is_the_same_whichever_side_changed() {
    let reference = textured(12);
    let changed = with_changed(&reference, MOST_DIFFERING + 1);
    assert_eq!(differing(&changed, &reference), MOST_DIFFERING + 1);
    assert!(!looks_same(&changed, &reference));
}

#[test]
fn any_channel_counts_alpha_does_not() {
    let reference = textured(13);
    for channel in 0..3 {
        let mut crop = reference.clone();
        let at = (30 * SIDE + 30) * 4 + channel;
        crop[at] ^= 1;
        assert_eq!(differing(&reference, &crop), 1, "channel {channel}");
    }
    // Alpha alone, everywhere: not a difference. The bytes differ, so this
    // is not the fast path.
    let crop: Vec<u8> = reference
        .as_chunks::<4>()
        .0
        .iter()
        .flat_map(|p| [p[0], p[1], p[2], 0])
        .collect();
    assert_eq!(differing(&reference, &crop), 0);
    assert!(looks_same(&reference, &crop));
}

#[test]
fn only_the_centre_is_compared() {
    // The reference's 2-px border is never looked at: change all of it.
    let flat = plain([40, 50, 60]);
    let mut reference = flat.clone();
    for y in 0..SIDE {
        for x in 0..SIDE {
            let inside = (MARGIN..MARGIN + 60).contains(&x) && (MARGIN..MARGIN + 60).contains(&y);
            if !inside {
                reference[(y * SIDE + x) * 4] = 200;
            }
        }
    }
    assert_eq!(differing(&reference, &flat), 0);
    assert!(looks_same(&reference, &flat));
    // One centre corner pixel is.
    let mut corner = flat.clone();
    corner[(MARGIN * SIDE + MARGIN) * 4] = 200;
    assert_eq!(differing(&corner, &flat), 1);
}

#[test]
fn a_different_image_differs() {
    let a = textured(21);
    let b = textured(22);
    assert!(differing(&a, &b) > CENTRE_PIXELS * 9 / 10);
    assert!(!looks_same(&a, &b));
    let black = plain([0, 0, 0]);
    let white = plain([255, 255, 255]);
    assert_eq!(differing(&black, &white), CENTRE_PIXELS);
    assert!(!looks_same(&black, &white));
    // Off by one level in one channel, everywhere.
    assert_eq!(
        differing(&plain([0, 0, 90]), &plain([1, 0, 90])),
        CENTRE_PIXELS
    );
}

#[test]
fn the_rule_agrees_with_the_spec_on_random_pairs() {
    // Textured references against crops with a few hundred changed pixels
    // and a shift: the helper in spec196 is the rule.
    let big = noise(31, 80, 80);
    let reference = window(&big, 80, 8, 8);
    for (n, left, top) in [(50, 9, 8), (150, 8, 10), (300, 7, 7), (140, 10, 9)] {
        let crop = with_changed(&window(&big, 80, left, top), n);
        assert_eq!(
            differing(&reference, &crop),
            spec196::differing(&reference, &crop),
            "{n} changed, at {left}, {top}"
        );
    }
}

#[test]
fn the_prototype_corpus_pairs() {
    for &(app, id, class, count) in CORPUS {
        let (reference, candidate) = corpus_pair(app, id);
        assert_eq!(
            spec196::differing(&reference, &candidate),
            count,
            "{app} {id}"
        );
        assert_eq!(differing(&reference, &candidate), count, "{app} {id}");
        let want = matches!(class, Class::Same | Class::Shift);
        assert_eq!(
            looks_same(&reference, &candidate),
            want,
            "{app} {id} ({class:?}): {count} differ"
        );
        assert_ne!(reference, candidate, "{app} {id} is not the fast path");
    }
}

#[test]
fn the_corpus_shift_pairs_need_the_shift() {
    // Compared without a shift, they would not match: the shift is what
    // lets them through.
    for &(app, id, class, _) in CORPUS {
        if class != Class::Shift {
            continue;
        }
        let (reference, candidate) = corpus_pair(app, id);
        let unshifted = (MARGIN..MARGIN + 60)
            .flat_map(|y| (MARGIN..MARGIN + 60).map(move |x| (y * SIDE + x) * 4))
            .filter(|&at| reference[at..at + 3] != candidate[at..at + 3])
            .count();
        assert!(unshifted > MOST_DIFFERING, "{app} {id}: {unshifted}");
        assert!(looks_same(&reference, &candidate), "{app} {id}");
    }
}

#[test]
fn an_image_of_the_wrong_size_never_matches_and_does_not_panic() {
    let good = textured(41);
    let short = good[..good.len() - 4].to_vec();
    let long = [good.clone(), vec![0, 0, 0, 255]].concat();
    for bad in [
        &short,
        &long,
        &Vec::new(),
        &plain([1, 2, 3])[..100].to_vec(),
    ] {
        assert_eq!(differing(bad, &good), CENTRE_PIXELS, "{} bytes", bad.len());
        assert_eq!(differing(&good, bad), CENTRE_PIXELS, "{} bytes", bad.len());
        assert_eq!(differing(bad, bad), CENTRE_PIXELS, "{} bytes", bad.len());
        assert!(!looks_same(bad, &good));
        assert!(!looks_same(&good, bad));
        assert!(!looks_same(bad, bad), "equal bytes of the wrong size");
    }
    assert_eq!(
        spec196::wrong_size(short.len()),
        "the reference image is the wrong size (16380 bytes, not 16384: 64×64 RGBA)"
    );
}
