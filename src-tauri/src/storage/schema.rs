pub const SCHEMA_SQL: &str = r#"
CREATE TABLE IF NOT EXISTS trace_meta (
    key   VARCHAR PRIMARY KEY,
    value VARCHAR
);

CREATE TABLE IF NOT EXISTS threads (
    pid          INTEGER,
    tid          INTEGER,
    process_name VARCHAR,
    thread_name  VARCHAR,
    is_main      BOOLEAN,
    PRIMARY KEY (pid, tid)
);

CREATE TABLE IF NOT EXISTS spans (
    span_id      BIGINT PRIMARY KEY,
    parent_id    BIGINT,
    pid          INTEGER,
    tid          INTEGER,
    span_type    VARCHAR,
    cookie       BIGINT,
    category     VARCHAR,
    name         VARCHAR,
    thread_name  VARCHAR,
    start_ms     DOUBLE,
    duration_ms  DOUBLE,
    cpu_time_ms  DOUBLE,
    wait_time_ms DOUBLE
);

CREATE TABLE IF NOT EXISTS counters (
    ts_ms    DOUBLE,
    pid      INTEGER,
    tid      INTEGER,
    category VARCHAR,
    name     VARCHAR,
    value    DOUBLE
);

CREATE TABLE IF NOT EXISTS thread_states (
    pid         INTEGER,
    tid         INTEGER,
    start_ms    DOUBLE,
    duration_ms DOUBLE,
    state       VARCHAR,
    wait_reason VARCHAR,
    cpu_core    INTEGER
);

CREATE TABLE IF NOT EXISTS callstacks (
    stack_hash  BIGINT,
    depth       INTEGER,
    module_name VARCHAR,
    symbol_name VARCHAR,
    address     VARCHAR,
    PRIMARY KEY (stack_hash, depth)
);

CREATE TABLE IF NOT EXISTS cpu_samples (
    sample_id  BIGINT PRIMARY KEY,
    ts_ms      DOUBLE,
    pid        INTEGER,
    tid        INTEGER,
    cpu_core   INTEGER,
    weight     DOUBLE,
    stack_hash BIGINT
);

CREATE TABLE IF NOT EXISTS system_metrics (
    bucket_ms       BIGINT,
    pid             INTEGER,
    process_cpu_pct DOUBLE,
    memory_rss_mb   DOUBLE,
    gpu_time_ms     DOUBLE,
    fps             DOUBLE,
    PRIMARY KEY (bucket_ms, pid)
);

CREATE TABLE IF NOT EXISTS frame_janks (
    frame_id       BIGINT PRIMARY KEY,
    pid            INTEGER,
    start_ms       DOUBLE,
    duration_ms    DOUBLE,
    budget_ms      DOUBLE,
    dropped_frames DOUBLE,
    jank_level     VARCHAR
);
"#;
