//! Authoritative text for world-readable signs, notes, and journals.
//! Frontends receive only the stable ID in frame HUD data and resolve text
//! through this table, keeping browser and Android wording identical.

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(u8)]
pub enum ReadableId {
    BirchDirectory = 1,
    MaintenanceNote = 2,
    SurvivorJournal = 3,
    CountyDirectory = 4,
    CraftsmanNote = 5,
    GroceryNotice = 6,
    FuelPrices = 7,
    RoadDowntownLeft = 8,
    RoadDowntownStraight = 9,
    RoadDowntownRight = 10,
    RoadHospitalLeft = 11,
    RoadHospitalStraight = 12,
    RoadHospitalRight = 13,
    RoadLakeLeft = 14,
    RoadLakeStraight = 15,
    RoadLakeRight = 16,
}

impl ReadableId {
    pub fn from_u8(value: u8) -> Option<Self> {
        match value {
            1 => Some(Self::BirchDirectory),
            2 => Some(Self::MaintenanceNote),
            3 => Some(Self::SurvivorJournal),
            4 => Some(Self::CountyDirectory),
            5 => Some(Self::CraftsmanNote),
            6 => Some(Self::GroceryNotice),
            7 => Some(Self::FuelPrices),
            8 => Some(Self::RoadDowntownLeft),
            9 => Some(Self::RoadDowntownStraight),
            10 => Some(Self::RoadDowntownRight),
            11 => Some(Self::RoadHospitalLeft),
            12 => Some(Self::RoadHospitalStraight),
            13 => Some(Self::RoadHospitalRight),
            14 => Some(Self::RoadLakeLeft),
            15 => Some(Self::RoadLakeStraight),
            16 => Some(Self::RoadLakeRight),
            _ => None,
        }
    }
    pub const fn title(self) -> &'static str {
        match self {
            Self::BirchDirectory => "Birch Street directory",
            Self::MaintenanceNote => "Maintenance note",
            Self::SurvivorJournal => "Survivor journal",
            Self::CountyDirectory => "County directory",
            Self::CraftsmanNote => "Craftsman house note",
            Self::GroceryNotice => "Market notice",
            Self::FuelPrices => "Fuel prices",
            Self::RoadDowntownLeft | Self::RoadDowntownStraight | Self::RoadDowntownRight => {
                "Road directions: Downtown"
            }
            Self::RoadHospitalLeft | Self::RoadHospitalStraight | Self::RoadHospitalRight => {
                "Road directions: Hospital"
            }
            Self::RoadLakeLeft | Self::RoadLakeStraight | Self::RoadLakeRight => {
                "Road directions: Lake"
            }
        }
    }
    pub const fn body(self) -> &'static str {
        match self {
            Self::BirchDirectory => {
                "Birch Street homes are numbered from the corner. Keep the porch light in sight. Pickup is at the gas station, beside the fuel price sign northeast of here."
            }
            Self::MaintenanceNote => {
                "The spare key is taped beneath the third shelf. Check the door before you leave."
            }
            Self::SurvivorJournal => {
                "Noise carries after dusk. Move quietly, and keep an exit in view."
            }
            Self::CountyDirectory => {
                "County roads radiate from the town center. Bridges and marked routes are safest after dusk."
            }
            Self::CraftsmanNote => {
                "Porch light stays on. The spare key is under the kitchen sink, and the pantry is stocked."
            }
            Self::FuelPrices => "Fuel unavailable. Pay inside.",
            Self::RoadDowntownLeft => "Downtown: turn left at the marked junction.",
            Self::RoadDowntownStraight => "Downtown: continue straight at the marked junction.",
            Self::RoadDowntownRight => "Downtown: turn right at the marked junction.",
            Self::RoadHospitalLeft => "Hospital: turn left at the marked junction.",
            Self::RoadHospitalStraight => "Hospital: continue straight at the marked junction.",
            Self::RoadHospitalRight => "Hospital: turn right at the marked junction.",
            Self::RoadLakeLeft => "Lake: turn left at the marked junction.",
            Self::RoadLakeStraight => "Lake: continue straight at the marked junction.",
            Self::RoadLakeRight => "Lake: turn right at the marked junction.",
            Self::GroceryNotice => {
                "Store closed at dusk. Take only what you need, and keep the loading door clear."
            }
        }
    }
    pub const fn title_c(self) -> &'static std::ffi::CStr {
        match self {
            Self::BirchDirectory => c"Birch Street directory",
            Self::MaintenanceNote => c"Maintenance note",
            Self::SurvivorJournal => c"Survivor journal",
            Self::CountyDirectory => c"County directory",
            Self::CraftsmanNote => c"Craftsman house note",
            Self::GroceryNotice => c"Market notice",
            Self::FuelPrices => c"Fuel prices",
            Self::RoadDowntownLeft | Self::RoadDowntownStraight | Self::RoadDowntownRight => {
                c"Road directions: Downtown"
            }
            Self::RoadHospitalLeft | Self::RoadHospitalStraight | Self::RoadHospitalRight => {
                c"Road directions: Hospital"
            }
            Self::RoadLakeLeft | Self::RoadLakeStraight | Self::RoadLakeRight => {
                c"Road directions: Lake"
            }
        }
    }
    pub const fn body_c(self) -> &'static std::ffi::CStr {
        match self {
            Self::BirchDirectory => c"Birch Street homes are numbered from the corner. Keep the porch light in sight. Pickup is at the gas station, beside the fuel price sign northeast of here.",
            Self::MaintenanceNote => c"The spare key is taped beneath the third shelf. Check the door before you leave.",
            Self::SurvivorJournal => c"Noise carries after dusk. Move quietly, and keep an exit in view.",
            Self::CountyDirectory => c"County roads radiate from the town center. Bridges and marked routes are safest after dusk.",
            Self::CraftsmanNote => c"Porch light stays on. The spare key is under the kitchen sink, and the pantry is stocked.",
            Self::FuelPrices => c"Fuel unavailable. Pay inside.",
            Self::GroceryNotice => c"Store closed at dusk. Take only what you need, and keep the loading door clear.",
            Self::RoadDowntownLeft => c"Downtown: turn left at the marked junction.",
            Self::RoadDowntownStraight => c"Downtown: continue straight at the marked junction.",
            Self::RoadDowntownRight => c"Downtown: turn right at the marked junction.",
            Self::RoadHospitalLeft => c"Hospital: turn left at the marked junction.",
            Self::RoadHospitalStraight => c"Hospital: continue straight at the marked junction.",
            Self::RoadHospitalRight => c"Hospital: turn right at the marked junction.",
            Self::RoadLakeLeft => c"Lake: turn left at the marked junction.",
            Self::RoadLakeStraight => c"Lake: continue straight at the marked junction.",
            Self::RoadLakeRight => c"Lake: turn right at the marked junction.",
        }
    }
}

pub fn readable_text(id: u8) -> Option<(u8, &'static str, &'static str)> {
    ReadableId::from_u8(id).map(|value| (value as u8, value.title(), value.body()))
}
