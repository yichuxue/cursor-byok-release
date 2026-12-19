use std::io::Cursor;

use image::{ImageFormat, Rgb, RgbImage};
use uuid::Uuid;

use crate::{model::ContentPart, Error, Result};

pub(super) const PROMPT: &str = "What are the colors of the four vertical stripes in the image, from left to right? Reply with exactly four space-separated words from this list: red, green, blue, yellow, black, white. Colors may repeat. Do not add any other text.";

const SIDE: u32 = 128;
const PALETTE: [(&str, [u8; 3]); 6] = [
    ("red", [255, 0, 0]),
    ("green", [0, 255, 0]),
    ("blue", [0, 0, 255]),
    ("yellow", [255, 255, 0]),
    ("black", [0, 0, 0]),
    ("white", [255, 255, 255]),
];

fn random_color(previous: Option<usize>) -> usize {
    loop {
        let sample = usize::from(Uuid::new_v4().as_bytes()[0]);
        let index = sample % PALETTE.len();
        if sample < 256 / PALETTE.len() * PALETTE.len() && previous != Some(index) {
            return index;
        }
    }
}

pub(super) struct Answer([&'static str; 4]);

impl Answer {
    pub(super) fn matches(&self, output: &str) -> bool {
        let mut words = output.split_whitespace();
        self.0.iter().all(|expected| {
            words
                .next()
                .is_some_and(|word| word.eq_ignore_ascii_case(expected))
        }) && words.next().is_none()
    }
}

pub(super) fn challenge() -> Result<(ContentPart, Answer)> {
    let mut previous = None;
    let stripes = std::array::from_fn(|_| {
        let index = random_color(previous);
        previous = Some(index);
        PALETTE[index]
    });
    let image = RgbImage::from_fn(SIDE, SIDE, |column, _| {
        Rgb(stripes[column as usize * stripes.len() / SIDE as usize].1)
    });
    let mut encoded = Cursor::new(Vec::new());
    image
        .write_to(&mut encoded, ImageFormat::Png)
        .map_err(|_| Error::Provider("could not encode the image test".into()))?;
    let part = ContentPart::Image {
        mime_type: "image/png".into(),
        data: encoded.into_inner(),
    };
    Ok((part, Answer(stripes.map(|(name, _)| name))))
}
