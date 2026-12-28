use std::fmt;

macro_rules! define_vrs {
    ($(($variant:ident, $bytes:literal, $long:literal, $width:expr, $description:literal)),+ $(,)?) => {
        /// A DICOM value representation.
        #[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
        #[non_exhaustive]
        pub enum Vr {
            $(
                #[doc = $description]
                $variant,
            )+
        }

        impl Vr {
            /// Decodes the two uppercase bytes of a known value representation.
            #[must_use]
            pub const fn from_bytes(bytes: [u8; 2]) -> Option<Self> {
                match &bytes {
                    $($bytes => Some(Self::$variant),)+
                    _ => None,
                }
            }

            /// Returns the two uppercase bytes of this value representation.
            #[must_use]
            pub const fn to_bytes(self) -> [u8; 2] {
                match self {
                    $(Self::$variant => *$bytes,)+
                }
            }

            /// Whether Explicit VR uses reserved bytes followed by a 32-bit value length.
            #[must_use]
            pub const fn uses_long_length(self) -> bool {
                match self {
                    $(Self::$variant => $long,)+
                }
            }

            /// The size in bytes of one binary value, when the VR has a fixed width.
            #[must_use]
            pub const fn fixed_width(self) -> Option<u32> {
                match self {
                    $(Self::$variant => $width,)+
                }
            }
        }
    };
}

define_vrs!(
    (AE, b"AE", false, None, "Application Entity"),
    (AS, b"AS", false, None, "Age String"),
    (AT, b"AT", false, Some(4), "Attribute Tag"),
    (CS, b"CS", false, None, "Code String"),
    (DA, b"DA", false, None, "Date"),
    (DS, b"DS", false, None, "Decimal String"),
    (DT, b"DT", false, None, "Date Time"),
    (FL, b"FL", false, Some(4), "Floating Point Single"),
    (FD, b"FD", false, Some(8), "Floating Point Double"),
    (IS, b"IS", false, None, "Integer String"),
    (LO, b"LO", false, None, "Long String"),
    (LT, b"LT", false, None, "Long Text"),
    (OB, b"OB", true, None, "Other Byte"),
    (OD, b"OD", true, Some(8), "Other Double"),
    (OF, b"OF", true, Some(4), "Other Float"),
    (OL, b"OL", true, Some(4), "Other Long"),
    (OV, b"OV", true, Some(8), "Other Very Long"),
    (OW, b"OW", true, Some(2), "Other Word"),
    (PN, b"PN", false, None, "Person Name"),
    (SH, b"SH", false, None, "Short String"),
    (SL, b"SL", false, Some(4), "Signed Long"),
    (SQ, b"SQ", true, None, "Sequence of Items"),
    (SS, b"SS", false, Some(2), "Signed Short"),
    (ST, b"ST", false, None, "Short Text"),
    (SV, b"SV", true, Some(8), "Signed Very Long"),
    (TM, b"TM", false, None, "Time"),
    (UC, b"UC", true, None, "Unlimited Characters"),
    (UI, b"UI", false, None, "Unique Identifier"),
    (UL, b"UL", false, Some(4), "Unsigned Long"),
    (UN, b"UN", true, None, "Unknown"),
    (
        UR,
        b"UR",
        true,
        None,
        "Universal Resource Identifier or Locator"
    ),
    (US, b"US", false, Some(2), "Unsigned Short"),
    (UT, b"UT", true, None, "Unlimited Text"),
    (UV, b"UV", true, Some(8), "Unsigned Very Long"),
);

impl Vr {
    /// Text representations whose encoding follows Specific Character Set (0008,0005).
    pub const fn uses_specific_character_set(self) -> bool {
        matches!(
            self,
            Self::LO | Self::LT | Self::PN | Self::SH | Self::ST | Self::UC | Self::UT
        )
    }

    /// Text representations, including those restricted to the default repertoire.
    pub const fn is_text(self) -> bool {
        self.uses_specific_character_set()
            || matches!(
                self,
                Self::AE
                    | Self::AS
                    | Self::CS
                    | Self::DA
                    | Self::DS
                    | Self::DT
                    | Self::IS
                    | Self::TM
                    | Self::UI
                    | Self::UR
            )
    }

    /// Text representations in which a backslash separates multiple values.
    pub const fn is_multi_text(self) -> bool {
        self.is_text() && !matches!(self, Self::LT | Self::ST | Self::UT | Self::UR)
    }
}

impl fmt::Display for Vr {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(std::str::from_utf8(&self.to_bytes()).expect("VR bytes are ASCII"))
    }
}

impl std::str::FromStr for Vr {
    type Err = crate::Error;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        value
            .as_bytes()
            .try_into()
            .ok()
            .and_then(Self::from_bytes)
            .ok_or_else(|| crate::error::invalid("invalid DICOM value representation"))
    }
}
