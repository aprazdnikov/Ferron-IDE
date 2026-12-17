use super::*;
use crate::Diagnostic;

type Filter = dyn Fn(&Diagnostic) -> Option<DiagnosticSeverity>;

pub struct DiagnosticPresentation {
    revision: usize,
    filters: HashMap<String, Box<Filter>>,
}
impl gpui::Global for DiagnosticPresentation {}

impl DiagnosticPresentation {
    pub fn install<F>(cx: &mut gpui::App, filters: impl IntoIterator<Item = (String, F)>)
    where
        F: Fn(&Diagnostic) -> Option<DiagnosticSeverity> + 'static,
    {
        let revision = Self::revision(cx) + 1;
        let filters = filters
            .into_iter()
            .map(|(name, filter)| (name, Box::new(filter) as Box<Filter>))
            .collect();
        cx.set_global(Self { revision, filters });
    }

    pub fn revision(cx: &gpui::App) -> usize {
        cx.try_global::<Self>().map_or(0, |policy| policy.revision)
    }
}

impl BufferSnapshot {
    pub fn for_diagnostic_display(mut self, cx: &gpui::App) -> Self {
        if self.has_diagnostics()
            && let Some(policy) = cx.try_global::<DiagnosticPresentation>()
        {
            let language = self
                .language()
                .map(|language| language.name().to_string())
                .unwrap_or_else(|| "LSP".to_owned());
            let Some(filter) = policy.filters.get(&language) else {
                return self;
            };
            let mut projected = TreeMap::default();
            for (server, diagnostics) in self.diagnostics.iter() {
                let mut changes = HashMap::default();
                for entry in diagnostics
                    .iter()
                    .filter(|entry| entry.diagnostic.is_primary)
                {
                    let diagnostic = &entry.diagnostic;
                    let level = filter(diagnostic);
                    if level != Some(diagnostic.severity) {
                        changes.insert(diagnostic.group_id, level);
                    }
                }
                if changes.is_empty() {
                    projected.insert(*server, diagnostics.clone());
                    continue;
                }
                // Related entries must disappear together with their primary diagnostic.
                let visible = diagnostics.iter().filter_map(|entry| {
                    let mut entry = entry.clone();
                    if let Some(level) = changes.get(&entry.diagnostic.group_id) {
                        let severity = (*level)?;
                        if entry.diagnostic.is_primary {
                            entry.diagnostic.severity = severity;
                        }
                    }
                    Some(entry)
                });
                let set = DiagnosticSet::from_sorted_entries(visible, &self.text);
                if !set.is_empty() {
                    projected.insert(*server, set);
                }
            }
            self.diagnostics = projected;
        }
        self
    }
}
