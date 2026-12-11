//! The rows `undercroft ingest imd` and `undercroft ingest wimd` load, as a
//! card needs them.

use sqlx::PgPool;

/// Which nation's index an LSOA is ranked in. The two are built differently,
/// so a rank in one never compares with a rank in the other.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Index {
    /// The English Indices of Deprivation 2025 (IMD 2025).
    England,
    /// The Welsh Index of Multiple Deprivation 2025 (WIMD 2025).
    Wales,
}

impl Index {
    /// The index an LSOA21 code is ranked in: `E01…` in England's, `W01…` in
    /// Wales's. Anything else (Scottish data zones, a code from elsewhere) in
    /// neither.
    pub fn of(lsoa21: &str) -> Option<Self> {
        let well_formed = lsoa21.len() == 9 && lsoa21[3..].bytes().all(|b| b.is_ascii_digit());
        match lsoa21.get(..3) {
            Some("E01") if well_formed => Some(Self::England),
            Some("W01") if well_formed => Some(Self::Wales),
            _ => None,
        }
    }

    /// The dataset (and table) it is loaded as.
    pub fn dataset(self) -> &'static str {
        match self {
            Self::England => "imd",
            Self::Wales => "wimd",
        }
    }

    /// How many LSOAs it ranks.
    pub fn lsoas(self) -> u32 {
        match self {
            Self::England => 33_755,
            Self::Wales => 1_917,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::England => "English Index of Multiple Deprivation 2025",
            Self::Wales => "Welsh Index of Multiple Deprivation 2025",
        }
    }

    pub fn nation(self) -> &'static str {
        match self {
            Self::England => "England",
            Self::Wales => "Wales",
        }
    }

    /// Its domains: the table's column prefix and the name the publisher
    /// gives it.
    fn domains(self) -> &'static [(&'static str, &'static str)] {
        match self {
            Self::England => &[
                ("income", "Income"),
                ("employment", "Employment"),
                ("education", "Education, Skills and Training"),
                ("health", "Health Deprivation and Disability"),
                ("crime", "Crime"),
                ("housing", "Barriers to Housing and Services"),
                ("environment", "Living Environment"),
            ],
            Self::Wales => &[
                ("income", "Income"),
                ("employment", "Employment"),
                ("health", "Health"),
                ("education", "Education"),
                ("access", "Access to Services"),
                ("housing", "Housing"),
                ("community_safety", "Community Safety"),
                ("environment", "Physical Environment"),
            ],
        }
    }
}

/// One LSOA's place in its nation's index.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Deprivation {
    pub index: Index,
    pub lsoa21: String,
    pub lsoa_name: String,
    pub district: String,
    /// 1 is the most deprived.
    pub rank: i32,
    /// 1 is the most deprived tenth.
    pub decile: i16,
    /// Most deprived first; ties in the publisher's order.
    pub domains: Vec<Domain>,
}

/// One domain's rank (1 is the most deprived).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Domain {
    pub key: &'static str,
    pub name: &'static str,
    pub rank: i32,
}

/// `lsoa21`'s row of `index`, if the table has it.
pub(super) async fn read(
    pool: &PgPool,
    index: Index,
    lsoa21: &str,
) -> Result<Option<Deprivation>, sqlx::Error> {
    let domains = index.domains();
    // The ranks in the order of `domains`.
    let sql = match index {
        Index::England => {
            "SELECT lsoa21, lsoa_name, district, rank, decile, ARRAY[income_rank, \
             employment_rank, education_rank, health_rank, crime_rank, housing_rank, \
             environment_rank] FROM imd WHERE lsoa21 = $1"
        }
        Index::Wales => {
            "SELECT lsoa21, lsoa_name, district, rank, decile, ARRAY[income_rank, \
             employment_rank, health_rank, education_rank, access_rank, housing_rank, \
             community_safety_rank, environment_rank] FROM wimd WHERE lsoa21 = $1"
        }
    };
    let row: Option<(String, String, String, i32, i16, Vec<i32>)> = sqlx::query_as(sql)
        .bind(lsoa21)
        .fetch_optional(pool)
        .await?;
    Ok(
        row.map(|(lsoa21, lsoa_name, district, rank, decile, ranks)| {
            let mut domains: Vec<Domain> = domains
                .iter()
                .zip(ranks)
                .map(|(&(key, name), rank)| Domain { key, name, rank })
                .collect();
            domains.sort_by_key(|domain| domain.rank);
            Deprivation {
                index,
                lsoa21,
                lsoa_name,
                district,
                rank,
                decile,
                domains,
            }
        }),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_lsoa_code_picks_the_nation_s_index() {
        assert_eq!(Index::of("E01014370"), Some(Index::England));
        assert_eq!(Index::of("W01002019"), Some(Index::Wales));
        for neither in [
            "S01006506",
            "95AA01S1",
            "E0101437",
            "E02000001",
            "E01O14370",
            "",
        ] {
            assert_eq!(Index::of(neither), None, "{neither}");
        }
    }
}
