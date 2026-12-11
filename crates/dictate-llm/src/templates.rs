//! Note templates (SPEC §6.1).

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct SectionSpec {
    pub key: String,
    pub title: String,
    /// Instruction for the model describing what belongs in this section.
    pub instruction: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Template {
    pub id: String,
    pub name: String,
    pub sections: Vec<SectionSpec>,
}

fn s(key: &str, title: &str, instruction: &str) -> SectionSpec {
    SectionSpec {
        key: key.into(),
        title: title.into(),
        instruction: instruction.into(),
    }
}

impl Template {
    pub fn builtin(id: &str) -> Option<Template> {
        let (name, sections) = match id {
            "lecture" => (
                "Lecture or talk",
                vec![
                    s(
                        "key_points",
                        "Key points",
                        "Main ideas and arguments, in teaching order.",
                    ),
                    s(
                        "concepts",
                        "Key concepts & definitions",
                        "Terms the speaker defined or explained, as 'Term: definition'.",
                    ),
                    s(
                        "examples",
                        "Examples & formulas",
                        "Worked examples, formulas, numbers or cases mentioned.",
                    ),
                    s(
                        "questions",
                        "Questions raised",
                        "Questions asked by anyone, with the answer if one was given.",
                    ),
                    s(
                        "exam",
                        "Likely exam points",
                        "Anything the speaker flagged as important, assessed, or 'on the exam'.",
                    ),
                    s("actions", "To do", "Assignments, readings, deadlines."),
                ],
            ),
            "meeting" => (
                "Meeting",
                vec![
                    s(
                        "decisions",
                        "Decisions",
                        "Decisions that were actually agreed, not proposals.",
                    ),
                    s(
                        "actions",
                        "Action items",
                        "Tasks someone committed to. Format: 'Owner — task (due date if stated)'.",
                    ),
                    s("key_points", "Discussion", "Main topics and positions."),
                    s(
                        "questions",
                        "Open questions",
                        "Unresolved questions or disagreements.",
                    ),
                    s(
                        "risks",
                        "Risks & blockers",
                        "Risks, blockers or concerns raised.",
                    ),
                ],
            ),
            "standup" => (
                "Stand-up",
                vec![
                    s(
                        "updates",
                        "Updates",
                        "What each person did / will do, as 'Name: update'.",
                    ),
                    s(
                        "blockers",
                        "Blockers",
                        "Anything blocking progress, with who can help.",
                    ),
                    s(
                        "actions",
                        "Action items",
                        "Follow-ups someone committed to.",
                    ),
                ],
            ),
            "interview" => (
                "Interview",
                vec![
                    s(
                        "key_points",
                        "Highlights",
                        "Notable answers and experience.",
                    ),
                    s(
                        "evidence",
                        "Evidence for criteria",
                        "Concrete examples the candidate gave.",
                    ),
                    s(
                        "concerns",
                        "Concerns",
                        "Gaps or concerns, stated neutrally.",
                    ),
                    s("actions", "Next steps", "Agreed next steps."),
                ],
            ),
            "sales_call" => (
                "Sales call",
                vec![
                    s(
                        "needs",
                        "Customer needs",
                        "Problems and goals the customer described.",
                    ),
                    s("objections", "Objections", "Concerns or objections raised."),
                    s(
                        "decisions",
                        "Agreements",
                        "Anything agreed (pricing, pilot, timeline).",
                    ),
                    s("actions", "Next steps", "Follow-ups with owners."),
                ],
            ),
            "site_visit" => (
                "Site visit",
                vec![
                    s("findings", "Findings", "Observations and measurements."),
                    s(
                        "risks",
                        "Safety & risks",
                        "Hazards or compliance issues mentioned.",
                    ),
                    s(
                        "actions",
                        "Follow-ups",
                        "Repairs, orders or tasks with owners.",
                    ),
                ],
            ),
            _ => return None,
        };
        Some(Template {
            id: id.into(),
            name: name.into(),
            sections,
        })
    }

    pub fn builtin_ids() -> &'static [&'static str] {
        &[
            "lecture",
            "meeting",
            "standup",
            "interview",
            "sales_call",
            "site_visit",
        ]
    }

    /// Custom templates are shared as JSON files.
    pub fn from_json(json: &str) -> Result<Template, serde_json::Error> {
        serde_json::from_str(json)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn all_builtins_load() {
        for id in Template::builtin_ids() {
            let t = Template::builtin(id);
            assert!(t.is_some_and(|t| !t.sections.is_empty()), "{id}");
        }
        assert!(Template::builtin("nope").is_none());
    }
}
