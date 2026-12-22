//! Icons of the hub's web pages, inline SVG from lucide-static 1.89.0
//! (<https://lucide.dev>, ISC; some derived from Feather, MIT). See
//! `vendor/lucide/LICENSE`.

/// An icon whose shapes are `body`, drawn at 24 units in the text's color.
macro_rules! icon {
    ($body:literal) => {
        concat!(
            "<svg class='icon' viewBox='0 0 24 24' fill='none' stroke='currentColor' \
             stroke-width='1.75' stroke-linecap='round' stroke-linejoin='round' \
             aria-hidden='true' focusable='false'>",
            $body,
            "</svg>"
        )
    };
}

pub(super) const CHEVRON_LEFT: &str = icon!("<path d='m15 18-6-6 6-6'/>");
pub(super) const CHEVRON_RIGHT: &str = icon!("<path d='m9 18 6-6-6-6'/>");
pub(super) const CODE: &str =
    icon!("<path d='m18 16 4-4-4-4'/><path d='m6 8-4 4 4 4'/><path d='m14.5 4-5 16'/>");
pub(super) const LINK: &str = icon!(
    "<path d='m11 6 1.5-1.5a5 5 0 0 1 8.415 3.51A5 5 0 0 1 19.5 11.5L18 13'/>\
     <path d='m13 18-1.5 1.5a5 5 0 0 1-8.415-3.51A5 5 0 0 1 4.5 12.5L6 11'/>\
     <path d='m9 15 6-6'/>"
);
pub(super) const CHECK: &str = icon!("<path d='M20 6 9 17l-5-5'/>");
pub(super) const DOWNLOAD: &str = icon!(
    "<path d='M12 15V3'/><path d='M21 15v4a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2v-4'/>\
     <path d='m7 10 5 5 5-5'/>"
);
pub(super) const MESSAGE: &str = icon!(
    "<path d='M22 17a2 2 0 0 1-2 2H6.828a2 2 0 0 0-1.414.586l-2.202 2.202A.71.71 0 0 1 \
     2 21.286V5a2 2 0 0 1 2-2h16a2 2 0 0 1 2 2z'/>"
);
pub(super) const CLOSE: &str = icon!("<path d='M18 6 6 18'/><path d='m6 6 12 12'/>");
pub(super) const ARROW_UP: &str = icon!("<path d='m5 12 7-7 7 7'/><path d='M12 19V5'/>");
pub(super) const FILE_TEXT: &str = icon!(
    "<path d='M6 22a2 2 0 0 1-2-2V4a2 2 0 0 1 2-2h8a2.4 2.4 0 0 1 1.704.706l3.588 3.588A2.4 2.4 0 0 1 \
     20 8v12a2 2 0 0 1-2 2z'/><path d='M14 2v5a1 1 0 0 0 1 1h5'/><path d='M10 9H8'/>\
     <path d='M16 13H8'/><path d='M16 17H8'/>"
);
pub(super) const EYE: &str = icon!(
    "<path d='M2.062 12.348a1 1 0 0 1 0-.696 10.75 10.75 0 0 1 19.876 0 1 1 0 0 1 0 .696 \
     10.75 10.75 0 0 1-19.876 0'/><circle cx='12' cy='12' r='3'/>"
);
