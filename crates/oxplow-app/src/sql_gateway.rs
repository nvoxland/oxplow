//! The SQL gateway (P4.1, `.context/semantic-layer.md`): the one way a
//! query reaches the semantic layer — MCP `oxplow_query_sql` and IPC `query_sql`, pages,
//! advisories, entity metrics, extension checks and source inputs all go
//! through it. The database crate's `SemanticLayer` owns the mechanics
//! (the single-read check, the recording authorizer, `query_only`, the
//! row cap and timeout); the gateway is where what needs the rest of the
//! app joins them — the metric functions (`metric_grid()`, P4.5;
//! `metric_findings()`, P4.8) and dataset freshness (P4.6).

use oxplow_db::{
    Database, Reads, SemanticLayer, SqlCell, SqlQuery, SqlQueryResult, TempTable, TempView,
};
use oxplow_domain::DomainError;

#[derive(Clone)]
pub struct SqlGateway {
    layer: SemanticLayer,
    /// What `metric_grid()` reads metrics through; `None` for a gateway
    /// that serves the engine itself (its entity metrics).
    engine: Option<std::sync::Arc<crate::metric_engine::MetricEngine>>,
    /// When each dataset last changed, for a result's `freshness` (P4.6).
    watermarks: Option<std::sync::Arc<crate::datasets_changed::DatasetWatermarks>>,
    /// Temp views every query recreates on its connection: a check's
    /// overlay of what an extension declares but hasn't published (P7.C6).
    overlay: std::sync::Arc<Vec<TempView>>,
    /// What a result's `coverage` and `generation` come from.
    collection: Option<std::sync::Arc<Collection>>,
    /// The project's activation boundary. A gateway built alone has its own,
    /// which nothing has activated: it serves the current load.
    activation: std::sync::Arc<crate::extension::extension_activation::ExtensionActivation>,
    /// The event types the log speaks (the app's; core's unless set):
    /// what a review reads logged events through.
    vocabulary: oxplow_domain::vocabulary::VocabularyHandle,
    /// What the live datasets (`crate::live_datasets`) are read from; shared by
    /// every clone, bound once by the app.
    live: std::sync::Arc<crate::live_datasets::LiveDatasets>,
    /// What makes the stored things a query names by their keys
    /// (`crate::on_demand`); shared by every clone, bound once by the app.
    on_demand: std::sync::Arc<crate::on_demand::OnDemand>,
    /// The active language set the scripts a check or a review dry-runs
    /// parse with (the app's; none declared until it is set).
    languages: crate::extension::language_set::LanguagesHandle,
    /// How long each read made before a query runs may take.
    read_deadline: std::time::Duration,
}

/// What a query result says about the data behind it: which collectors
/// feed the datasets it read and how they stand, and the catalog's
/// generation (`crate::collection_coverage`).
pub struct Collection {
    pub jobs: std::sync::Arc<crate::extension::job_runs::JobRuns>,
    pub ai: std::sync::Arc<crate::ai_service::AiService>,
    pub feeds: std::sync::Arc<crate::collection_coverage::Feeds>,
    pub db: Database,
    pub catalog: std::sync::Arc<crate::extension::extension_catalog::ExtensionCatalog>,
    /// The store and file services (`store.sql`, `files.*`).
    pub services: std::sync::Arc<crate::extension::extension_services::ExtensionServices>,
    pub layout: oxplow_config::layout::Layout,
    pub global_dir: std::path::PathBuf,
    pub secrets: std::sync::Arc<dyn oxplow_ai::secrets::SecretStore>,
}

/// How long reading what a query names may take before it runs: its live
/// datasets, its `metric_grid()` and its `metric_findings()`. Git, the file
/// tree and a metric's history are real work, so the 5 s a query's execution
/// gets is not enough, but a stuck read must still end the call.
const READ_DEADLINE: std::time::Duration = std::time::Duration::from_secs(30);

/// `work`, which reads `what`, or an error once `deadline` passes: a stuck
/// read ends the call rather than holding it forever.
async fn within<T>(
    deadline: std::time::Duration,
    what: &str,
    work: impl std::future::Future<Output = Result<T, DomainError>>,
) -> Result<T, DomainError> {
    tokio::time::timeout(deadline, work).await.map_err(|_| {
        DomainError::Invalid(format!(
            "query_sql: reading {what} timed out after {deadline:?}"
        ))
    })?
}

impl SqlGateway {
    pub fn new(db: Database) -> Self {
        Self {
            layer: SemanticLayer::new(db),
            engine: None,
            watermarks: None,
            overlay: std::sync::Arc::new(Vec::new()),
            collection: None,
            activation: std::sync::Arc::new(
                crate::extension::extension_activation::ExtensionActivation::new(),
            ),
            vocabulary: oxplow_domain::vocabulary::VocabularyHandle::core(),
            live: std::sync::Arc::new(crate::live_datasets::LiveDatasets::default()),
            on_demand: std::sync::Arc::new(crate::on_demand::OnDemand::default()),
            languages: Default::default(),
            read_deadline: READ_DEADLINE,
        }
    }

    /// Give each read made before a query runs `deadline`.
    #[cfg(test)]
    pub(crate) fn with_read_deadline(mut self, deadline: std::time::Duration) -> Self {
        self.read_deadline = deadline;
        self
    }

    /// Dry-run scripts with the app's active `languages`.
    pub fn with_languages(
        mut self,
        languages: crate::extension::language_set::LanguagesHandle,
    ) -> Self {
        self.languages = languages;
        self
    }

    /// The language set a dry-run script parses with, as active now.
    pub fn languages(&self) -> std::sync::Arc<oxplow_code_metrics::Languages> {
        self.languages.current()
    }

    /// The handle the app binds the live datasets' sources through.
    pub fn live_datasets(&self) -> &crate::live_datasets::LiveDatasets {
        &self.live
    }

    /// The handle the app binds what makes on-demand reads through.
    pub fn on_demand(&self) -> &crate::on_demand::OnDemand {
        &self.on_demand
    }

    /// A gateway over `db` that reads metrics too (`metric_grid()`,
    /// `metric_findings()`) from the facts in `db`: what a check dry-runs a
    /// metric's page on, outside a running oxplow.
    pub fn with_metrics(db: Database) -> Self {
        let engine =
            crate::metric_engine::MetricEngine::new(oxplow_db::SqliteFactStore::new(db.clone()));
        Self::new(db).with_engine(engine)
    }

    /// Speak `vocabulary` (the app's).
    pub fn with_vocabulary(
        mut self,
        vocabulary: oxplow_domain::vocabulary::VocabularyHandle,
    ) -> Self {
        self.vocabulary = vocabulary;
        self
    }

    /// Say how current the collected data behind a query is, and which
    /// catalog generation it ran against.
    pub fn with_collection(mut self, collection: Collection) -> Self {
        self.collection = Some(std::sync::Arc::new(collection));
        self
    }

    /// Pin queries to the project's extension generation: the boundary the
    /// project's other services share. Set before the gateway is cloned.
    pub fn with_activation(
        mut self,
        activation: std::sync::Arc<crate::extension::extension_activation::ExtensionActivation>,
    ) -> Self {
        self.activation = activation;
        self
    }

    pub(crate) fn request_activation(&self) {
        self.activation.request();
    }

    /// Re-enter a retained run's reader scope before looking up declarations.
    /// Boxes `future` up front (see `ExtensionActivation::read`).
    pub(crate) fn read_in<'a, F>(
        &'a self,
        run: &'a oxplow_domain::run::RunContext,
        future: F,
    ) -> impl std::future::Future<Output = Result<F::Output, DomainError>> + 'a
    where
        F: std::future::Future + 'a,
    {
        let future = Box::pin(future);
        async move {
            let run = self.activation.pin_run(run).await?;
            let pin = run
                .host_generation::<crate::extension::extension_activation::GenerationPin>()
                .expect("pinned gateway context");
            self.activation.read_pinned(pin, future).await
        }
    }

    /// Retain this gateway's generation before looking up declarations or
    /// handlers which a later query/invocation will use. Standalone gateways
    /// execute directly; nested scopes inherit their current pin.
    pub(crate) fn read_generation<'a, F>(
        &'a self,
        future: F,
    ) -> impl std::future::Future<Output = Result<F::Output, DomainError>> + 'a
    where
        F: std::future::Future + 'a,
    {
        self.activation.read(future)
    }

    /// `run`, carrying the generation this task already reads under when it
    /// carries none. A collector's host calls run on its script worker's
    /// thread, where the task's pin isn't visible: with the pin in the run
    /// they reuse it, where a fresh read would queue behind a waiting
    /// activation that waits on this task's read.
    pub(crate) fn with_current_pin(
        &self,
        run: oxplow_domain::run::RunContext,
    ) -> oxplow_domain::run::RunContext {
        use crate::extension::extension_activation::GenerationPin;
        if run.host_generation::<GenerationPin>().is_some() {
            return run;
        }
        match self.activation.current_pin() {
            Some(pin) => run.with_host_generation(std::sync::Arc::new(pin)),
            None => run,
        }
    }

    pub(crate) async fn pin_run(
        &self,
        run: &oxplow_domain::run::RunContext,
    ) -> Result<oxplow_domain::run::RunContext, DomainError> {
        self.activation.pin_run(run).await
    }

    /// Spawned/script worker calls must re-enter using the retained host pin;
    /// task-local inheritance alone does not cross those task/thread boundaries.
    pub(crate) async fn run_in(
        &self,
        run: &oxplow_domain::run::RunContext,
        query: SqlQuery,
    ) -> Result<SqlQueryResult, DomainError> {
        let run = self.activation.pin_run(run).await?;
        let pin = run
            .host_generation::<crate::extension::extension_activation::GenerationPin>()
            .expect("pinned gateway context");
        self.activation
            .read_pinned(pin, self.run_unpinned(query))
            .await?
    }

    /// A separate private state reader for script hosts sharing this project's
    /// resources. State never enters `run`, overlays, datasets or SQL results.
    pub(crate) fn state_source(&self) -> Option<crate::extension::extension_state::StateSource> {
        self.collection.as_ref().map(|resources| {
            crate::extension::extension_state::StateSource::new(
                crate::extension::extension_state::StateHost::new(
                    resources.catalog.clone(),
                    resources.layout.checkout().to_path_buf(),
                ),
                resources.db.clone(),
            )
        })
    }

    pub(crate) fn jobs_source(
        &self,
    ) -> Option<std::sync::Arc<crate::extension::job_runs::JobRuns>> {
        self.collection
            .as_ref()
            .map(|resources| resources.jobs.clone())
    }

    pub(crate) fn extension_services(
        &self,
    ) -> Option<std::sync::Arc<crate::extension::extension_services::ExtensionServices>> {
        self.collection
            .as_ref()
            .map(|resources| resources.services.clone())
    }

    pub(crate) fn ai_source(&self) -> Option<std::sync::Arc<crate::ai_service::AiService>> {
        self.collection
            .as_ref()
            .map(|resources| resources.ai.clone())
    }

    pub(crate) fn configuration_source(
        &self,
    ) -> Option<crate::extension::extension_configuration::ConfigurationSource> {
        self.collection.as_ref().map(|resources| {
            crate::extension::extension_configuration::ConfigurationSource::new(
                crate::extension::extension_configuration::ConfigurationHost::new(
                    resources.catalog.clone(),
                    &resources.layout,
                )
                .with_settings(resources.global_dir.clone(), resources.secrets.clone()),
                resources.db.clone(),
            )
        })
    }

    /// This gateway with `views` created (in order) for every query it
    /// runs or checks — what a check reads an extension's unpublished
    /// datasets and unsynced entities through.
    pub fn with_overlay(&self, views: Vec<TempView>) -> Self {
        let mut out = self.clone();
        out.overlay = std::sync::Arc::new(views);
        out
    }

    /// Say how fresh each read dataset is (P4.6).
    pub fn with_watermarks(
        mut self,
        watermarks: std::sync::Arc<crate::datasets_changed::DatasetWatermarks>,
    ) -> Self {
        self.watermarks = Some(watermarks);
        self
    }

    fn fresh(&self, mut out: SqlQueryResult) -> SqlQueryResult {
        if let Some(w) = &self.watermarks {
            out.freshness = w.freshness(&out.reads.datasets);
        }
        out
    }

    /// Read metrics in SQL through `engine` (`metric_grid()`, P4.5).
    pub fn with_engine(mut self, engine: crate::metric_engine::MetricEngine) -> Self {
        self.engine = Some(std::sync::Arc::new(engine));
        self
    }

    /// Run one read-only query; the result says what it read. A query
    /// reading metrics — `metric_grid()`, `metric_findings()` — has them
    /// computed first, before any connection is taken, and runs against
    /// them as temp tables.
    pub async fn run(&self, query: SqlQuery) -> Result<SqlQueryResult, DomainError> {
        self.activation.read(self.run_unpinned(query)).await?
    }

    async fn run_unpinned(&self, mut query: SqlQuery) -> Result<SqlQueryResult, DomainError> {
        if query.dataset_policy.is_some()
            && (crate::metric_grid::plan(&query.sql)?.is_some()
                || crate::metric_findings::plan(&query.sql)?.is_some())
        {
            return Err(DomainError::Invalid(
                "bounded dataset grants cannot use metric_grid()/metric_findings(); query granted published datasets instead".into()
            ));
        }
        // Boxed: the engine reads entity metrics through a gateway, so
        // this future contains another `run`.
        let (sql, temp, views, measures) = Box::pin(self.materialize(
            &query.sql,
            query.stream,
            Some(&query.params),
            query.dataset_policy.as_ref(),
        ))
        .await?;
        query.sql = sql;
        query.temp.extend(temp);
        query.temp_views.extend(self.overlay.iter().cloned());
        query.temp_views.extend(views);
        let mut out = self.layer.run(query).await?;
        // The metric functions' measures, and any a `read_measure()` named.
        out.reads.measures.extend(measures);
        out.reads.measures.sort();
        out.reads.measures.dedup();
        if let Some(c) = &self.collection {
            out.coverage = c.feeds.coverage(&c.db, &out.reads.datasets).await?;
            out.generation = Some(
                self.activation
                    .current_pin()
                    .and_then(|pin| pin.generation().map(str::to_string))
                    .unwrap_or_else(|| c.catalog.generation(c.layout.checkout())),
            );
        } else if let Some(generation) = self
            .activation
            .current_pin()
            .and_then(|pin| pin.generation().map(str::to_string))
        {
            out.generation = Some(generation);
        }
        Ok(self.fresh(out))
    }

    /// `sql` with its metric functions and live datasets computed (run with
    /// `params`) or only resolved (a check, `None`): the rewritten SQL, its
    /// temp tables, and the measures behind them. Each function is planned
    /// over the SQL the previous one rewrote, so their offsets hold.
    async fn materialize(
        &self,
        sql: &str,
        stream: Option<i64>,
        params: Option<&oxplow_db::SqlParams>,
        policy: Option<&oxplow_db::semantic_layer::DatasetReadPolicy>,
    ) -> Result<(String, Vec<TempTable>, Vec<TempView>, Vec<String>), DomainError> {
        let with_rows = params.is_some();
        let mut sql = sql.to_string();
        let mut temp = Vec::new();
        let mut measures = Vec::new();
        // The live datasets it names are read now, before a connection is
        // taken. A run with nothing bound to read them is refused rather
        // than answered from the empty stub; a check only compiles.
        let live = crate::live_datasets::LiveDatasets::named_in(&sql)?;
        // What a run isn't granted is neither read nor made for it: the
        // query would be refused when it runs, after the work was done.
        if let Some(policy) = policy {
            for name in &live {
                policy.allows(&format!("v_{name}"))?;
            }
        }
        if with_rows && !live.is_empty() && !self.live.is_bound() {
            return Err(DomainError::Invalid(format!(
                "v_{} is read live, and this gateway has nothing to read it from",
                live[0]
            )));
        }
        // What it names by its keys is stored first (`crate::on_demand`).
        if let Some(params) = params {
            for request in crate::on_demand::requests(&sql, params)? {
                if let Some(policy) = policy {
                    policy.allows(&format!("v_{}", request.dataset))?;
                }
                self.on_demand.ensure(&request, stream).await;
            }
        }
        let (live_tables, live_views) = within(
            self.read_deadline,
            "the live datasets it names",
            self.live.materialize(&live, stream, &sql, params),
        )
        .await?;
        temp.extend(live_tables);
        if let Some(plan) = crate::metric_grid::plan(&sql)? {
            let grid = within(
                self.read_deadline,
                "its metric_grid()",
                plan.materialize(&sql, self.engine()?, stream, with_rows),
            )
            .await?;
            sql = grid.sql;
            temp.push(grid.table);
            measures.extend(grid.measures);
        }
        if let Some(plan) = crate::metric_findings::plan(&sql)? {
            let found = within(
                self.read_deadline,
                "its metric_findings()",
                plan.materialize(&sql, self.engine()?, with_rows),
            )
            .await?;
            sql = found.sql;
            temp.push(found.table);
            measures.extend(found.measures);
        }
        measures.sort();
        measures.dedup();
        Ok((sql, temp, live_views, measures))
    }

    fn engine(&self) -> Result<&crate::metric_engine::MetricEngine, DomainError> {
        self.engine.as_deref().ok_or_else(|| {
            DomainError::Invalid(
                "metric_grid() and metric_findings() aren't available here (no metric engine)"
                    .into(),
            )
        })
    }

    /// [`Self::run`] with positional parameters — the short form.
    pub async fn query_sql(
        &self,
        sql: &str,
        params: Vec<SqlCell>,
        limit: Option<usize>,
    ) -> Result<SqlQueryResult, DomainError> {
        self.run(SqlQuery::new(sql).positional(params).limit(limit))
            .await
    }

    /// Check a query compiles as a read, without running it; say what it
    /// would read.
    pub async fn check(&self, sql: &str) -> Result<Reads, DomainError> {
        self.activation.read(self.check_unpinned(sql)).await?
    }

    async fn check_unpinned(&self, sql: &str) -> Result<Reads, DomainError> {
        // The metrics are resolved (a dimension checked) but not read; the
        // query compiles against empty tables.
        let (rewritten, temp, views, measures) =
            Box::pin(self.materialize(sql, None, None, None)).await?;
        let mut q = SqlQuery::new(rewritten).limit(Some(1));
        q.temp = temp;
        q.temp_views = self.overlay.to_vec();
        q.temp_views.extend(views);
        let mut reads = self.layer.check_with(q).await?;
        reads.measures = measures;
        Ok(reads)
    }

    /// Check extensions' datasets compile, publishing nothing (P4.9); `stubs`
    /// stand in for declared entities that haven't synced (P7.C6).
    pub async fn check_extension_datasets(
        &self,
        extensions: Vec<oxplow_db::datasets::ExtensionDatasets>,
        stubs: Vec<oxplow_db::datasets::EntityStub>,
    ) -> Result<oxplow_db::datasets::CheckedDatasets, DomainError> {
        self.layer.check_extension_datasets(extensions, stubs).await
    }

    /// The latest `limit` events of any of `types`, newest first.
    pub async fn recent_events(
        &self,
        types: Vec<String>,
        limit: usize,
    ) -> Result<Vec<oxplow_domain::StoredEvent>, DomainError> {
        self.activation
            .read(self.recent_events_unpinned(types, limit))
            .await?
    }

    async fn recent_events_unpinned(
        &self,
        types: Vec<String>,
        limit: usize,
    ) -> Result<Vec<oxplow_domain::StoredEvent>, DomainError> {
        self.layer.recent_events(types, limit).await
    }

    /// The event types the log speaks now.
    pub fn vocabulary(&self) -> std::sync::Arc<oxplow_domain::vocabulary::Vocabulary> {
        self.vocabulary.current()
    }

    /// `sql`, an extension's own (a page's or an advisory's), with each
    /// `config('/pointer')` replaced by the value in that extension's
    /// effective configuration as stored now. Nothing is read when `sql` has
    /// no such call. A change of settings applies to the next run.
    pub(crate) async fn with_extension_config(
        &self,
        ext: &crate::extension::extensions::Extension,
        sql: &str,
    ) -> Result<String, DomainError> {
        if oxplow_db::datasets::config_reads(sql)?.is_empty() {
            return Ok(sql.to_string());
        }
        let values = match ext.configuration.clone() {
            Some(declaration) => {
                let layout = &self
                    .collection
                    .as_ref()
                    .ok_or_else(|| {
                        DomainError::Invalid("extension settings require a project".into())
                    })?
                    .layout;
                Some(
                    crate::extension::extension_configuration::effective_values(
                        layout,
                        &self
                            .collection
                            .as_ref()
                            .expect("checked resources")
                            .global_dir,
                        &ext.namespace,
                        &declaration,
                    )
                    .map_err(|error| {
                        DomainError::Invalid(format!(
                            "the extension's settings can't be read: {error:?}"
                        ))
                    })?,
                )
            }
            None => None,
        };
        oxplow_db::datasets::substitute_config(sql, values.as_ref())
    }

    /// The name of every view in the database.
    pub async fn view_names(&self) -> Result<std::collections::HashSet<String>, DomainError> {
        self.activation.read(self.view_names_unpinned()).await?
    }

    async fn view_names_unpinned(&self) -> Result<std::collections::HashSet<String>, DomainError> {
        self.layer.view_names().await
    }
}

#[cfg(test)]
mod pin_tests {
    use super::*;
    use crate::extension::extension_activation::GenerationPin;
    use oxplow_domain::run::{Mode, RunContext};

    /// A run built while its task reads the generation carries that read's
    /// pin; outside a read it carries none.
    #[tokio::test]
    async fn a_run_built_under_a_read_carries_its_pin() {
        let gateway = SqlGateway::new(oxplow_db::Database::in_memory());
        let run = RunContext::core(oxplow_domain::Actor::System, Mode::External);
        let inside = gateway
            .read_generation(async { gateway.with_current_pin(run.clone()) })
            .await
            .unwrap();
        assert!(inside.host_generation::<GenerationPin>().is_some());
        let outside = gateway.with_current_pin(run.clone());
        assert!(outside.host_generation::<GenerationPin>().is_none());
    }
}

#[cfg(test)]
mod deadline_tests {
    use super::*;
    use std::time::Duration;

    /// A read that never answers ends with an error at the deadline; one
    /// that answers in time is passed through;
    #[tokio::test(start_paused = true)]
    async fn a_stuck_live_read_ends_at_the_deadline() {
        let stuck = within(
            Duration::from_secs(30),
            "a dataset",
            std::future::pending::<Result<(), DomainError>>(),
        )
        .await
        .unwrap_err();
        assert!(
            matches!(stuck, DomainError::Invalid(ref m) if m.contains("timed out")),
            "{stuck:?}"
        );
        assert_eq!(
            within(Duration::from_secs(30), "a dataset", async { Ok(7) })
                .await
                .unwrap(),
            7
        );
    }
}
