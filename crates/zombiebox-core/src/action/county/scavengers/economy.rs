//! Exact, widened supplies held by a scavenger group or carried between sites.
use crate::action::weapons::{Inventory, MEDKIT_MAX_STACK};
use crate::action::{CacheLoot, Weapon};

/// Personal medkit carry cap for county scavengers during resupply and looting.
pub(super) const SCAVENGER_MEDKIT_CAP: u8 = 2;

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(super) struct Supplies {
    pub weapons: [u32; Weapon::COUNT],
    pub ammo: [u32; Weapon::COUNT],
    pub medkits: u32,
}

impl Supplies {
    pub fn add_loot(&mut self, loot: CacheLoot) {
        if let Some(weapon) = loot.weapon {
            self.weapons[weapon.slot()] += 1;
        }
        for (weapon, count) in [
            (Weapon::Pistol, loot.pistol_ammo),
            (Weapon::Shotgun, loot.shotgun_ammo),
            (Weapon::RocketLauncher, loot.rockets),
            (Weapon::Flamethrower, loot.flame_fuel),
            (Weapon::AssaultRifle, loot.rifle_ammo),
        ] {
            self.ammo[weapon.slot()] += u32::from(count);
        }
        self.medkits += u32::from(loot.medkits);
    }

    /// An expedition carries at most one cache's modest load at a time.
    pub fn can_carry(&self, loot: CacheLoot) -> bool {
        let mut total = self.clone();
        total.add_loot(loot);
        let weapons: u64 = total.weapons.iter().map(|&n| u64::from(n)).sum();
        let ammo: u64 = total.ammo.iter().map(|&n| u64::from(n)).sum();
        weapons * 20 + ammo + u64::from(total.medkits) * 10 <= 300
    }

    /// Account for everything retained by a member when their roster slot dies.
    pub fn absorb_inventory(&mut self, inventory: &mut Inventory) {
        for weapon in Weapon::ALL {
            let slot = weapon.slot();
            if inventory.has_weapon(weapon) {
                self.weapons[slot] += 1;
            }
            self.ammo[slot] += u32::from(inventory.mag[slot]) + u32::from(inventory.reserve[slot]);
        }
        self.medkits += u32::from(inventory.medkits);
        *inventory = Inventory::new();
    }

    pub fn deposit(&mut self, other: &mut Self) {
        for slot in 0..Weapon::COUNT {
            self.weapons[slot] += std::mem::take(&mut other.weapons[slot]);
            self.ammo[slot] += std::mem::take(&mut other.ammo[slot]);
        }
        self.medkits += std::mem::take(&mut other.medkits);
    }

    /// Withdraw only what the shared inventory accepts up to the scavenger
    /// medkit cap; retain all excess in stock.
    pub fn equip(&mut self, inventory: &mut Inventory) {
        self.equip_armaments(inventory);
        self.equip_medkits_up_to(inventory, SCAVENGER_MEDKIT_CAP);
    }

    /// Withdraw weapons and ammunition accepted by `inventory`, retaining excess.
    pub fn equip_armaments(&mut self, inventory: &mut Inventory) {
        for weapon in Weapon::ALL {
            let slot = weapon.slot();
            let give_weapon = self.weapons[slot] > 0 && !inventory.has_weapon(weapon);
            let amount = self.ammo[slot].min(u32::from(u16::MAX)) as u16;
            let mut loot = CacheLoot {
                weapon: give_weapon.then_some(weapon),
                ..CacheLoot::default()
            };
            match weapon {
                Weapon::Axe => {}
                Weapon::Pistol => loot.pistol_ammo = amount,
                Weapon::Shotgun => loot.shotgun_ammo = amount,
                Weapon::RocketLauncher => loot.rockets = amount,
                Weapon::Flamethrower => loot.flame_fuel = amount,
                Weapon::AssaultRifle => loot.rifle_ammo = amount,
            }
            let remaining = inventory.accept_loot(loot);
            let leftover = match weapon {
                Weapon::Axe => 0,
                Weapon::Pistol => remaining.pistol_ammo,
                Weapon::Shotgun => remaining.shotgun_ammo,
                Weapon::RocketLauncher => remaining.rockets,
                Weapon::Flamethrower => remaining.flame_fuel,
                Weapon::AssaultRifle => remaining.rifle_ammo,
            };
            self.ammo[slot] -= u32::from(amount - leftover);
            if give_weapon && remaining.weapon.is_none() {
                self.weapons[slot] -= 1;
            }
        }
    }

    /// Top up `inventory.medkits` up to `cap` (clamped to `MEDKIT_MAX_STACK`).
    pub fn equip_medkits_up_to(&mut self, inventory: &mut Inventory, cap: u8) -> u8 {
        let cap = cap.min(MEDKIT_MAX_STACK);
        let needed = cap.saturating_sub(inventory.medkits);
        let offered = u32::from(needed).min(self.medkits) as u8;
        if offered == 0 {
            return 0;
        }
        let remaining = inventory.accept_loot(CacheLoot {
            medkits: offered,
            ..CacheLoot::default()
        });
        let taken = offered - remaining.medkits;
        self.medkits -= u32::from(taken);
        taken
    }

    /// Distribute stocked medkits fairly across a group of inventories:
    /// first bring every member up to 1, then up to `SCAVENGER_MEDKIT_CAP`,
    /// retaining any surplus in group stock.
    pub fn distribute_medkits(&mut self, inventories: &mut [&mut Inventory]) {
        for cap in [1, SCAVENGER_MEDKIT_CAP] {
            for inventory in inventories.iter_mut() {
                if self.medkits == 0 {
                    return;
                }
                self.equip_medkits_up_to(inventory, cap);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn cargo_capacity_counts_existing_and_offered_supplies() {
        let mut cargo = Supplies::default();
        let load = CacheLoot {
            pistol_ammo: 200,
            ..CacheLoot::default()
        };
        assert!(cargo.can_carry(load));
        cargo.add_loot(load);
        assert!(!cargo.can_carry(load));
        assert_eq!(cargo.ammo[Weapon::Pistol.slot()], 200);
    }

    #[test]
    fn death_accounts_for_equipment_and_loaded_and_reserve_ammo() {
        let mut inventory = Inventory::new();
        inventory.accept_loot(CacheLoot {
            weapon: Some(Weapon::Pistol),
            pistol_ammo: 30,
            medkits: 2,
            ..CacheLoot::default()
        });
        let mut lost = Supplies::default();
        lost.absorb_inventory(&mut inventory);
        assert_eq!(lost.weapons[Weapon::Pistol.slot()], 1);
        assert_eq!(lost.ammo[Weapon::Pistol.slot()], 30);
        assert_eq!(lost.medkits, 2);
        assert!(!inventory.has_weapon(Weapon::Pistol));
        assert_eq!(inventory.mag[Weapon::Pistol.slot()], 0);
        assert_eq!(inventory.reserve[Weapon::Pistol.slot()], 0);
    }

    #[test]
    fn transfer_keeps_duplicates_and_overflow() {
        let mut stock = Supplies::default();
        stock.add_loot(CacheLoot {
            weapon: Some(Weapon::Pistol),
            pistol_ammo: 200,
            medkits: 9,
            ..CacheLoot::default()
        });
        stock.add_loot(CacheLoot {
            weapon: Some(Weapon::Pistol),
            ..CacheLoot::default()
        });
        let mut inventory = Inventory::new();
        stock.equip(&mut inventory);
        assert_eq!(stock.weapons[Weapon::Pistol.slot()], 1);
        assert_eq!(
            u32::from(inventory.mag[1]) + u32::from(inventory.reserve[1]) + stock.ammo[1],
            200
        );
        assert_eq!(u32::from(inventory.medkits) + stock.medkits, 9);
        assert_eq!(inventory.medkits, SCAVENGER_MEDKIT_CAP);
        let mut stash = Supplies::default();
        let prior = stock.clone();
        stash.deposit(&mut stock);
        assert_eq!(stash, prior);
        assert_eq!(stock, Supplies::default());
    }

    #[test]
    fn distribute_medkits_tops_each_member_fairly_without_hoarding() {
        let mut stock = Supplies {
            medkits: 2,
            ..Supplies::default()
        };
        let mut a = Inventory::new();
        a.medkits = 1;
        let mut b = Inventory::new();
        let mut c = Inventory::new();
        stock.distribute_medkits(&mut [&mut a, &mut b, &mut c]);
        assert_eq!((a.medkits, b.medkits, c.medkits), (1, 1, 1));
        assert_eq!(stock.medkits, 0);

        stock.medkits = 10;
        stock.distribute_medkits(&mut [&mut a, &mut b, &mut c]);
        assert_eq!((a.medkits, b.medkits, c.medkits), (2, 2, 2));
        assert_eq!(stock.medkits, 7);
    }
}
