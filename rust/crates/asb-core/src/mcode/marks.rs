//! The canonical combining classes of Unicode 17, as far as the lower case of Turkish and Lithuanian needs them (`getDotType`
//! of ICU), as hexadecimal ranges. No used crate gives the class. The oracle test compares each mark.

/// The marks of the class 230: they sit above.
const ABOVE: &str = "300-314 33d-344 346 34a-34c 350-352 357 35b 363-36f 483-487 592-595 597-599 59c-5a1 5a8-5a9 5ab-5ac 5af 5c4 610-617 653-654 657-65b 65d-65e \
    6d6-6dc 6df-6e2 6e4 6e7-6e8 6eb-6ec 730 732-733 735-736 73a 73d 73f-741 743 745 747 749-74a 7eb-7f1 7f3 816-819 81b-823 825-827 829-82d \
    897-898 89c-89f 8ca-8ce 8d4-8e1 8e4-8e5 8e7-8e8 8ea-8ec 8f3-8f5 8f7-8f8 8fb-8ff 951 953-954 9fe f82-f83 f86-f87 135d-135f 17dd 193a 1a17 \
    1a75-1a7c 1ab0-1ab4 1abb-1abc 1ac1-1ac2 1ac5-1ac9 1acb-1adc 1ae0-1ae5 1ae7-1aea 1b6b 1b6d-1b73 1cd0-1cd2 1cda-1cdb 1ce0 1cf4 1cf8-1cf9 \
    1dc0-1dc1 1dc3-1dc9 1dcb-1dcc 1dd1-1df5 1dfb 1dfe 20d0-20d1 20d4-20d7 20db-20dc 20e1 20e7 20e9 20f0 2cef-2cf1 2de0-2dff a66f a674-a67d \
    a69e-a69f a6f0-a6f1 a8e0-a8f1 aab0 aab2-aab3 aab7-aab8 aabe-aabf aac1 fe20-fe26 fe2e-fe2f 10376-1037a 10a0f 10a38 10ae5 10d24-10d27 \
    10d69-10d6d 10eab-10eac 10f48-10f4a 10f4c 10f82 10f84 11100-11102 11366-1136c 11370-11374 1145e 16b30-16b36 1d185-1d189 1d1aa-1d1ad \
    1d242-1d244 1e000-1e006 1e008-1e018 1e01b-1e021 1e023-1e024 1e026-1e02a 1e08f 1e130-1e136 1e2ae 1e2ec-1e2ef 1e4ef 1e5ee 1e6e3 1e6e6 \
    1e6ee-1e6ef 1e6f5 1e944-1e949";

/// The marks of the other classes than 0 and 230.
const OTHER: &str = "315-33c 345 347-349 34d-34e 353-356 358-35a 35c-362 591 596 59a-59b 5a2-5a7 5aa 5ad-5ae 5b0-5bd 5bf 5c1-5c2 5c5 5c7 618-61a 64b-652 655-656 \
    65c 65f 670 6e3 6ea 6ed 711 731 734 737-739 73b-73c 73e 742 744 746 748 7f2 7fd 859-85b 899-89b 8cf-8d3 8e3 8e6 8e9 8ed-8f2 8f6 8f9-8fa 93c \
    94d 952 9bc 9cd a3c a4d abc acd b3c b4d bcd c3c c4d c55-c56 cbc ccd d3b-d3c d4d dca e38-e3a e48-e4b eb8-eba ec8-ecb f18-f19 f35 f37 f39 \
    f71-f72 f74 f7a-f7d f80 f84 fc6 1037 1039-103a 108d 1714-1715 1734 17d2 18a9 1939 193b 1a18 1a60 1a7f 1ab5-1aba 1abd 1abf-1ac0 1ac3-1ac4 \
    1aca 1add 1ae6 1aeb 1b34 1b44 1b6c 1baa-1bab 1be6 1bf2-1bf3 1c37 1cd4-1cd9 1cdc-1cdf 1ce2-1ce8 1ced 1dc2 1dca 1dcd-1dd0 1df6-1dfa 1dfc-1dfd \
    1dff 20d2-20d3 20d8-20da 20e5-20e6 20e8 20ea-20ef 2d7f 302a-302f 3099-309a a806 a82c a8c4 a92b-a92d a953 a9b3 a9c0 aab4 aaf6 abed fb1e \
    fe27-fe2d 101fd 102e0 10a0d 10a39-10a3a 10a3f 10ae6 10efa-10efb 10efd-10eff 10f46-10f47 10f4b 10f4d-10f50 10f83 10f85 11046 11070 1107f \
    110b9-110ba 11133-11134 11173 111c0 111ca 11235-11236 112e9-112ea 1133b-1133c 1134d 113ce-113d0 11442 11446 114c2-114c3 115bf-115c0 1163f \
    116b6-116b7 1172b 11839-1183a 1193d-1193e 11943 119e0 11a34 11a47 11a99 11c3f 11d42 11d44-11d45 11d97 11f41-11f42 1612f 16af0-16af4 \
    16ff0-16ff1 1bc9e 1d165-1d169 1d16d-1d172 1d17b-1d182 1d18a-1d18b 1e4ec-1e4ee 1e5ef 1e8d0-1e8d6 1e94a";

fn is_in(ranges: &str, char: char) -> bool {
    let code = |hex| u32::from_str_radix(hex, 16).unwrap_or(0);
    ranges
        .split(' ')
        .map(|range| range.split_once('-').unwrap_or((range, range)))
        .any(|(first, last)| (code(first)..=code(last)).contains(&u32::from(char)))
}

/// The mark after the marks at the start of `text` that do not sit above, when it sits above itself: its position and the mark.
pub(super) fn mark_above(text: &str) -> Option<(usize, char)> {
    text.char_indices().find(|(_, char)| !is_in(OTHER, *char)).filter(|(_, char)| is_in(ABOVE, *char))
}
