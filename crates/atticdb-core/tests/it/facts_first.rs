//! Facts first and the `kind` filter (design 0014, D131). A ranked page puts current facts
//! above turns. It doesn't pull in a fact from outside the page. `kind` keeps 1 kind only.

use crate::support::{indexed, open, options, scope};
use atticdb_core::{
    forget::Selector, Engine, Hit, NewFact, NewTurn, Role, SearchKind, SearchOrder, SearchQuery,
};
use atticdb_tape::SimDisk;
use std::sync::Arc;

fn say(engine: &Engine, text: &str) {
    let turn = NewTurn { role: Role::User, content: text.into(), meta: vec![] };
    engine.append(&scope("s1"), vec![turn], None).unwrap();
}

fn set(engine: &Engine, key: &str, text: &str) {
    let fact = NewFact { key: key.into(), content: text.into(), meta: vec![], agent: "a".into() };
    engine.fact_put("tenant", fact, None, None).unwrap();
}

/// A store with the test model when the build has one, so hybrid order works.
fn store(seed: u64) -> Engine {
    #[cfg(feature = "semantic")]
    let opts = atticdb_core::EngineOptions {
        embedder: Some(crate::support::TestEmbedder::new("test-1")),
        ..options()
    };
    #[cfg(not(feature = "semantic"))]
    let opts = options();
    open(Arc::new(SimDisk::new(seed)), opts)
}

/// Waits until the word index, and the vector index if any, cover every durable record.
fn ready(engine: &Engine) {
    indexed(engine);
    #[cfg(feature = "semantic")]
    let started = std::time::Instant::now();
    #[cfg(feature = "semantic")]
    loop {
        let m = engine.metrics().unwrap();
        if m.vector_index_lsn == m.durable_lsn {
            return;
        }
        assert!(started.elapsed().as_secs() < 20, "the vector index never caught up: {m:?}");
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
}

/// The ranked orders this build has.
fn ranked() -> Vec<SearchOrder> {
    #[allow(unused_mut)]
    let mut orders = vec![SearchOrder::Relevance];
    #[cfg(feature = "semantic")]
    orders.push(SearchOrder::Hybrid);
    orders
}

fn query(words: &str, order: SearchOrder, kind: Option<SearchKind>, limit: usize) -> SearchQuery {
    SearchQuery {
        query: words.into(),
        before: None,
        limit,
        max_bytes: 1 << 20,
        visits: 1 << 20,
        order,
        kind,
    }
}

/// A hit as `key=content` or `content`.
fn show(hit: &Hit) -> String {
    match hit {
        Hit::Turn { turn, .. } => String::from_utf8_lossy(&turn.content).into_owned(),
        Hit::Fact(fact) => format!("{}={}", fact.key, String::from_utf8_lossy(&fact.content)),
    }
}

/// 1 page of `query`.
fn page(engine: &Engine, query: SearchQuery) -> Vec<String> {
    engine.search("tenant", query).unwrap().hits.iter().map(show).collect()
}

/// Every page of `query`, following `next`.
fn pages(engine: &Engine, mut query: SearchQuery) -> Vec<String> {
    let mut found = Vec::new();
    loop {
        let page = engine.search("tenant", query.clone()).unwrap();
        found.extend(page.hits.iter().map(show));
        match page.next {
            Some(next) => query.before = Some(next),
            None => return found,
        }
    }
}

const FACT: &str = "payments/policy=the limit is 5";
const TURNS: [&str; 3] = ["retry limit was 3", "retry limit raised to 4", "retry limit talk again"];

/// 1 fact holding only "limit", then 3 turns holding "retry limit". The fact is the oldest
/// record and the weakest word match.
fn seeded(seed: u64) -> Engine {
    let engine = store(seed);
    set(&engine, "payments/policy", "the limit is 5");
    for text in TURNS {
        say(&engine, text);
    }
    ready(&engine);
    engine
}

#[test]
fn relevance_and_hybrid_pages_put_current_facts_first() {
    let engine = seeded(1);
    let found = page(&engine, query("retry limit", SearchOrder::Relevance, None, 10));
    let mut expected = vec![FACT];
    expected.extend(TURNS.iter().rev());
    assert_eq!(found, expected, "the fact first, then the turns newest first as before");
    #[cfg(feature = "semantic")]
    {
        let hybrid = |kind| page(&engine, query("retry limit", SearchOrder::Hybrid, kind, 10));
        let (all, facts, turns) =
            (hybrid(None), hybrid(Some(SearchKind::Fact)), hybrid(Some(SearchKind::Turn)));
        assert_eq!(facts, [FACT]);
        // The fused order of the test model. Words tie, so the vectors decide.
        assert_eq!(turns, [TURNS[1], TURNS[2], TURNS[0]]);
        // The full page is the facts, then the turns in the same order.
        assert_eq!(all, [facts, turns].concat());
    }
}

#[test]
fn newest_order_is_unchanged() {
    let engine = seeded(2);
    let newest = |kind, limit| pages(&engine, query("limit", SearchOrder::Newest, kind, limit));
    let mut expected: Vec<&str> = TURNS.iter().rev().copied().collect();
    expected.push(FACT);
    assert_eq!(newest(None, 10), expected, "newest first, the fact last");
    assert_eq!(newest(None, 1), expected, "1 hit per page, through the cursor");
    // A kind skips the other kind and keeps the order and the cursor.
    assert_eq!(newest(Some(SearchKind::Turn), 1), expected[..3]);
    assert_eq!(newest(Some(SearchKind::Fact), 1), [FACT]);
}

#[test]
fn a_fact_outside_the_page_is_not_pulled_in() {
    let engine = store(3);
    set(&engine, "payments/policy", "the limit is 5");
    for n in 1..=5 {
        say(&engine, &format!("retry limit note {n}"));
    }
    ready(&engine);
    for order in ranked() {
        let found = page(&engine, query("retry limit", order, None, 2));
        assert_eq!(found.len(), 2, "{order:?}");
        assert!(!found.contains(&FACT.to_owned()), "{order:?}: {found:?}");
        // The fact matches. A full page holds it, first.
        let full = page(&engine, query("retry limit", order, None, 10));
        assert_eq!((full.len(), full[0].as_str()), (6, FACT), "{order:?}");
    }
}

#[test]
fn kind_fact_returns_only_facts_and_fills_the_page() {
    let engine = store(4);
    let facts = [
        "deploy/a=retry limit fact 1",
        "deploy/b=retry limit fact 2",
        "deploy/c=retry limit fact 3",
    ];
    for fact in facts {
        let (key, content) = fact.split_once('=').unwrap();
        set(&engine, key, content);
    }
    for n in 1..=20 {
        say(&engine, &format!("retry limit turn {n}"));
    }
    ready(&engine);
    for order in [vec![SearchOrder::Newest], ranked()].concat() {
        let mut found = page(&engine, query("retry limit", order, Some(SearchKind::Fact), 3));
        found.sort();
        assert_eq!(found, facts, "{order:?}");
        let turns = page(&engine, query("retry limit", order, Some(SearchKind::Turn), 3));
        assert_eq!(turns.len(), 3, "{order:?}");
        assert!(
            turns.iter().all(|hit| hit.starts_with("retry limit turn")),
            "{order:?}: {turns:?}"
        );
    }
}

#[test]
fn a_query_naming_a_key_returns_that_fact_first() {
    let engine = store(5);
    set(&engine, "payments/retry-limit", "5 attempts");
    for text in ["payments retry limit was 3", "payments retry limit is 4 now, says chat"] {
        say(&engine, text);
    }
    ready(&engine);
    for order in ranked() {
        let found = page(&engine, query("payments/retry-limit", order, None, 10));
        assert_eq!(found.len(), 3, "{order:?}: {found:?}");
        assert_eq!(found[0], "payments/retry-limit=5 attempts", "{order:?}: {found:?}");
    }
}

#[test]
fn a_byte_capped_page_still_puts_facts_first() {
    let engine = store(6);
    // 2 + 16 bytes. It ties the newer turn below on words, so it fills 2nd.
    set(&engine, "k1", "retry limit five");
    // 16 bytes each.
    for text in ["retry limit four", "only limit here!", "only retry here!"] {
        say(&engine, text);
    }
    ready(&engine);
    let capped =
        SearchQuery { max_bytes: 34, ..query("retry limit", SearchOrder::Relevance, None, 10) };
    assert_eq!(page(&engine, capped), ["k1=retry limit five", "retry limit four"]);
    let full = page(&engine, query("retry limit", SearchOrder::Relevance, None, 10));
    assert_eq!((full.len(), full[0].as_str()), (4, "k1=retry limit five"));
}

#[test]
fn a_forgotten_fact_never_comes_back() {
    let engine = store(7);
    set(&engine, "payments/retry", "retry limit 5");
    set(&engine, "payments/retry", "retry limit 6");
    say(&engine, "retry limit chat about payments");
    ready(&engine);
    let found = page(&engine, query("retry limit", SearchOrder::Relevance, None, 10));
    assert_eq!(found[0], "payments/retry=retry limit 6", "{found:?}");
    engine.forget("tenant", Selector::FactKey("payments/retry".into()), None, None).unwrap();
    ready(&engine);
    let kinds = [None, Some(SearchKind::Fact), Some(SearchKind::Turn)];
    for order in [vec![SearchOrder::Newest], ranked()].concat() {
        for kind in kinds {
            for words in ["retry limit", "payments", "payments/retry"] {
                let found = pages(&engine, query(words, order, kind, 10));
                let leaked = found.iter().any(|hit| hit.starts_with("payments/retry="));
                assert!(!leaked, "{order:?} {kind:?} {words}: {found:?}");
            }
        }
    }
}

/// Hybrid order reads only the fused candidates: the top 100 by words and the top 100 by
/// vectors. `kind` skips turns after that. So a weak fact below both lists is missing from a
/// `kind=fact` hybrid page. Relevance order has no such depth, and finds it. This pins the
/// bound D131 documents. Changing it needs kind-aware candidates.
#[cfg(feature = "semantic")]
#[test]
fn hybrid_kind_fact_sees_only_the_fused_candidates() {
    let engine = store(8);
    // It holds "database" inside "databases" but not "postgres", so it ranks last by words.
    // Its words share no dimension with the query, so it ranks last by vectors too.
    set(&engine, "db/notes", "databases are hard");
    let turns: Vec<NewTurn> = (0..210)
        .map(|_| NewTurn { role: Role::User, content: "postgres database".into(), meta: vec![] })
        .collect();
    engine.append(&scope("s1"), turns, None).unwrap();
    ready(&engine);
    let fact = "db/notes=databases are hard";
    let words = "postgres database";
    let relevance = page(&engine, query(words, SearchOrder::Relevance, Some(SearchKind::Fact), 10));
    assert_eq!(relevance, [fact], "relevance order reads every match");
    let hybrid = page(&engine, query(words, SearchOrder::Hybrid, Some(SearchKind::Fact), 10));
    assert_eq!(hybrid, Vec::<String>::new(), "the fact is below both fused lists");
    let all = page(&engine, query(words, SearchOrder::Hybrid, None, 10));
    assert_eq!(all.len(), 10, "{all:?}");
    assert!(!all.contains(&fact.to_owned()), "it isn't pulled in either: {all:?}");
}

/// A `kind=fact` hybrid page is the same whether the search walks the newest records or
/// reads them from the index. Both word lists hold the turn, so the facts keep the
/// `kind=None` order.
#[cfg(feature = "semantic")]
#[test]
fn hybrid_kind_fact_order_does_not_depend_on_the_walk() {
    let open_with = |walk_first| {
        let opts = atticdb_core::EngineOptions {
            embedder: Some(crate::support::TestEmbedder::new("test-1")),
            search_walk_first: walk_first,
            ..options()
        };
        let engine = open(Arc::new(SimDisk::new(9)), opts);
        // By words: f1, then the turn, then f2. f1 and the turn tie, and f1 is newer.
        // By vectors: f2, then f1, then the turn, as each holds more noise words.
        say(&engine, "postgres deploy alpha bravo charlie delta echo");
        set(&engine, "db/f1", "postgres deploy alpha bravo charlie");
        set(&engine, "db/f2", "postgres release");
        ready(&engine);
        engine
    };
    let words = "postgres deploy";
    let expected = ["db/f1=postgres deploy alpha bravo charlie", "db/f2=postgres release"];
    // 1 << 20 walks every record. 0 reads every record from the index.
    for walk_first in [1 << 20, 0] {
        let engine = open_with(walk_first);
        let all = page(&engine, query(words, SearchOrder::Hybrid, None, 10));
        assert_eq!(all[..2], expected, "walk_first {walk_first}: {all:?}");
        let facts = page(&engine, query(words, SearchOrder::Hybrid, Some(SearchKind::Fact), 10));
        assert_eq!(facts, expected, "walk_first {walk_first}");
    }
}
