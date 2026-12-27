use crate::json::Json;

#[derive(Debug, Clone)]
pub struct HumorStyle {
    pub id: String,
    pub label: String,
    pub elo: f64,
    pub wins: u32,
    pub losses: u32,
}

impl HumorStyle {
    pub fn to_json(&self) -> Json {
        Json::obj(vec![
            ("id", Json::str(&self.id)),
            ("label", Json::str(&self.label)),
            ("elo", Json::u32(self.elo.round() as u32)),
            ("wins", Json::u32(self.wins)),
            ("losses", Json::u32(self.losses)),
        ])
    }

    pub fn from_json(v: &Json) -> Option<Self> {
        Some(HumorStyle {
            id: v.get_str("id")?,
            label: v.get_str("label").unwrap_or_default(),
            elo: v.get_u64("elo").unwrap_or(1000) as f64,
            wins: v.get_u32("wins").unwrap_or(0),
            losses: v.get_u32("losses").unwrap_or(0),
        })
    }
}

/// Pairwise Humor Arena + Taste Engine (SaveTheRbtz/humor 4-way Arena + lukuch/RoboComic persona duel).
/// Zero hardcoded AI-slop jokes: learns purely from Owner's real votes on live messages.
#[derive(Debug, Clone)]
pub struct HumorArena {
    pub styles: Vec<HumorStyle>,
    pub golden_lines: Vec<String>, // User-upvoted real hits (few-shot taste anchors)
    pub avoid_lines: Vec<String>,  // User-downvoted cringe/slop to avoid
    pub total_votes: u32,
}

impl HumorArena {
    pub fn default_new() -> Self {
        HumorArena {
            styles: vec![
                HumorStyle {
                    id: "deadpan_inversion".into(),
                    label: "Deadpan inversion (unexpected logical flip)".into(),
                    elo: 1000.0,
                    wins: 0,
                    losses: 0,
                },
                HumorStyle {
                    id: "callback_flip".into(),
                    label: "Persona duel callback (RoboComic counter-punch)".into(),
                    elo: 1000.0,
                    wins: 0,
                    losses: 0,
                },
                HumorStyle {
                    id: "understatement".into(),
                    label: "Dry understatement (surgical brevity)".into(),
                    elo: 1000.0,
                    wins: 0,
                    losses: 0,
                },
                HumorStyle {
                    id: "blunt_roast".into(),
                    label: "Blunt unfiltered roast (sharp colloquial)".into(),
                    elo: 1000.0,
                    wins: 0,
                    losses: 0,
                },
                HumorStyle {
                    id: "absurd_escalation".into(),
                    label: "Absurd literal escalation (Humor Mechanics)".into(),
                    elo: 1000.0,
                    wins: 0,
                    losses: 0,
                },
            ],
            golden_lines: Vec::new(),
            avoid_lines: Vec::new(),
            total_votes: 0,
        }
    }

    pub fn to_json(&self) -> Json {
        Json::obj(vec![
            (
                "styles",
                Json::Arr(self.styles.iter().map(|s| s.to_json()).collect()),
            ),
            (
                "golden_lines",
                Json::Arr(self.golden_lines.iter().map(Json::str).collect()),
            ),
            (
                "avoid_lines",
                Json::Arr(self.avoid_lines.iter().map(Json::str).collect()),
            ),
            ("total_votes", Json::u32(self.total_votes)),
        ])
    }

    pub fn from_json(v: &Json) -> Self {
        let styles = v
            .get("styles")
            .and_then(|a| a.as_arr())
            .map(|arr| {
                arr.iter()
                    .filter_map(HumorStyle::from_json)
                    .collect::<Vec<_>>()
            })
            .filter(|v| !v.is_empty())
            .unwrap_or_else(|| Self::default_new().styles);
        HumorArena {
            styles,
            golden_lines: v.get_str_vec("golden_lines"),
            avoid_lines: v.get_str_vec("avoid_lines"),
            total_votes: v.get_u32("total_votes").unwrap_or(0),
        }
    }

    /// 4-way pairwise vote from SaveTheRbtz/humor Arena:
    /// outcome: "a_wins" | "b_wins" | "both_good" | "both_bad"
    pub fn record_pairwise(&mut self, style_a: &str, style_b: &str, outcome: &str) {
        let idx_a = self.styles.iter().position(|s| s.id == style_a);
        let idx_b = self.styles.iter().position(|s| s.id == style_b);
        let (Some(ia), Some(ib)) = (idx_a, idx_b) else {
            return;
        };
        if ia == ib {
            return;
        }
        let ra = self.styles[ia].elo;
        let rb = self.styles[ib].elo;
        let ea = 1.0 / (1.0 + 10.0_f64.powf((rb - ra) / 400.0));
        let eb = 1.0 - ea;
        let k = 24.0;

        match outcome {
            "a_wins" => {
                self.styles[ia].elo = ra + k * (1.0 - ea);
                self.styles[ib].elo = rb + k * (0.0 - eb);
                self.styles[ia].wins += 1;
                self.styles[ib].losses += 1;
            }
            "b_wins" => {
                self.styles[ia].elo = ra + k * (0.0 - ea);
                self.styles[ib].elo = rb + k * (1.0 - eb);
                self.styles[ib].wins += 1;
                self.styles[ia].losses += 1;
            }
            "both_good" => {
                self.styles[ia].elo = ra + 8.0;
                self.styles[ib].elo = rb + 8.0;
                self.styles[ia].wins += 1;
                self.styles[ib].wins += 1;
            }
            "both_bad" => {
                self.styles[ia].elo = (ra - 14.0).max(600.0);
                self.styles[ib].elo = (rb - 14.0).max(600.0);
                self.styles[ia].losses += 1;
                self.styles[ib].losses += 1;
            }
            _ => return,
        }
        self.total_votes += 1;
    }

    /// Vote directly on a live chat message: "hit" (funny/sharp) or "slop" (cringe/flat).
    pub fn rate_message(&mut self, text: &str, vote: &str) {
        let trimmed = text.trim();
        if trimmed.is_empty() {
            return;
        }
        let snippet: String = trimmed.chars().take(180).collect();
        match vote {
            "hit" => {
                self.avoid_lines.retain(|x| x != &snippet);
                if !self.golden_lines.contains(&snippet) {
                    self.golden_lines.push(snippet);
                    if self.golden_lines.len() > 8 {
                        self.golden_lines.remove(0);
                    }
                }
                self.total_votes += 1;
            }
            "slop" => {
                self.golden_lines.retain(|x| x != &snippet);
                if !self.avoid_lines.contains(&snippet) {
                    self.avoid_lines.push(snippet);
                    if self.avoid_lines.len() > 8 {
                        self.avoid_lines.remove(0);
                    }
                }
                self.total_votes += 1;
            }
            _ => {}
        }
    }

    /// Compact ~40-80 token taste directive for Prompt Capsule (zero bloat).
    pub fn capsule_hint(&self, banter_level: &str) -> String {
        if banter_level == "clean" {
            return "Chat style: clean, direct technical prose (no jokes).".into();
        }
        let mut sorted = self.styles.clone();
        sorted.sort_by(|a, b| {
            b.elo
                .partial_cmp(&a.elo)
                .unwrap_or(std::cmp::Ordering::Equal)
        });
        let top: Vec<String> = sorted.iter().take(2).map(|s| s.id.clone()).collect();
        let mut out = format!(
            "Humor Mechanics (level={}): multistep Premise->Incongruity->Short Punchline (no AI-slop, no emojis, skip if not genuinely sharp). Top Elo mechanics: [{}].",
            banter_level,
            top.join(", ")
        );
        if !self.golden_lines.is_empty() {
            let last_two: Vec<&str> = self
                .golden_lines
                .iter()
                .rev()
                .take(2)
                .map(|s| s.as_str())
                .collect();
            out.push_str(&format!(
                " Owner-liked tone examples: \"{}\".",
                last_two.join("\" | \"")
            ));
        }
        if !self.avoid_lines.is_empty() {
            let last_two: Vec<&str> = self
                .avoid_lines
                .iter()
                .rev()
                .take(2)
                .map(|s| s.as_str())
                .collect();
            out.push_str(&format!(
                " Avoid cringe/slop like: \"{}\".",
                last_two.join("\" | \"")
            ));
        }
        out
    }
}
