//! The reader of launched tokens' markets (`wallet/dahba/src/market.rs`): what a launchpad's site
//! shows to somebody who has no wallet, and what no wallet keeps. A wallet that owns nothing
//! follows the chain and is told to keep every move of every market; the reader writes each
//! move down for good and answers from what it wrote: the tokens that trade, a token's trades,
//! the bars of its chart, and what a day did to it.
//!
//! It holds no coins and signs nothing. What it wrote down can be read off the chain again:
//! losing its folder costs a new read of the chain and nothing else.
//!
//! The moves of one market are a line: each begins on the state the one before left. A block
//! that leaves the chain takes its moves with it, and the move that comes instead begins on an
//! earlier state. The book sees that and drops what was written after that state, so a trade
//! that the chain did not keep does not stay on a chart.

use dahba_wallet::{Market, MarketStep, token::Descriptor};
use serde::{Deserialize, Serialize};
use std::{
    collections::{HashMap, HashSet},
    fs,
    io::{self, Write},
    path::{Path, PathBuf},
};

/// A market's state as a step names it: the tokens it holds, the fees it owes, the coins it sits on
pub type Stands = (i64, i64, u64);

/// What the chart can be asked for, and how many seconds each is
pub const RESOLUTIONS: [(&str, u64); 6] = [("1", 60), ("5", 300), ("15", 900), ("60", 3600), ("240", 14_400), ("1D", 86_400)];
/// The most bars one answer holds
pub const MOST_BARS: usize = 5_000;
/// How far back a move that begins on an earlier state is looked for
const LOOKS_BACK: usize = 200;
const DAY: u64 = 24 * 3600 * 1000;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Side {
    Buy,
    Sell,
    /// A move that trades nothing: the fees paid out
    Other,
}

/// One move of a token's market, as it is written down
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Move {
    /// The transaction
    pub id: String,
    pub token: String,
    /// The time of the block that took it, in milliseconds since 1970
    pub time: u64,
    pub daa_score: u64,
    pub side: Side,
    /// The tokens bought or sold, in the token's smallest unit
    pub tokens: u64,
    /// The coins paid for them, fee and all, or got for them, the fee taken off: in sompi
    pub coins: u64,
    /// Coins for one whole token in the market before and after it
    pub price_before: f64,
    pub price: f64,
    pub before: Stands,
    pub after: Stands,
}

/// The market a token's holding in this state is
fn market(descriptor: &Descriptor, stands: Stands) -> Option<Market> {
    Some(Market {
        tokens: u64::try_from(stands.0).ok()?,
        coins: stands.2,
        fees: u64::try_from(stands.1).ok()?,
        virtual_coins: descriptor.virtual_coins,
        virtual_tokens: descriptor.virtual_tokens,
        creator_fee_bps: descriptor.creator_fee_bps,
    })
}

/// Whether a token was launched into a market of the launchpad's kind: the whole supply in it,
/// trading against coins, its fees in coins. The market beside a supply (the one coins themselves
/// trade on against dollars) counts virtual tokens and is none of these.
pub fn is_launched(descriptor: &Descriptor) -> bool {
    descriptor.has_market() && descriptor.virtual_tokens == 0
}

impl Move {
    /// The move a step of the chain is, for a token of the launchpad's kind
    pub fn of(step: &MarketStep, descriptor: &Descriptor) -> Option<Self> {
        if !is_launched(descriptor) {
            return None;
        }
        let (was, now) = (market(descriptor, step.before)?, market(descriptor, step.after)?);
        let side = match now.tokens.cmp(&was.tokens) {
            std::cmp::Ordering::Less => Side::Buy,
            std::cmp::Ordering::Greater => Side::Sell,
            std::cmp::Ordering::Equal => Side::Other,
        };
        Some(Self {
            id: step.transaction_id.to_string(),
            token: step.token.to_string(),
            time: step.time,
            daa_score: step.daa_score,
            side,
            tokens: now.tokens.abs_diff(was.tokens),
            // What the market's output grew or shrank by is what the trader paid or got
            coins: if side == Side::Other { 0 } else { now.coins.abs_diff(was.coins) },
            price_before: was.price(descriptor.decimals),
            price: now.price(descriptor.decimals),
            before: step.before,
            after: step.after,
        })
    }

    pub fn is_trade(&self) -> bool {
        self.side != Side::Other
    }
}

/// What taking a move did to the book
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Taken {
    /// Written down as the newest of its market
    Added,
    /// It was there already
    Known,
    /// Written down in place of this many that the chain did not keep
    Instead(usize),
}

/// The bars of a chart, the way TradingView's own data adapter asks for them (its "UDF" shape)
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct Bars {
    pub s: &'static str,
    pub t: Vec<u64>,
    pub o: Vec<f64>,
    pub h: Vec<f64>,
    pub l: Vec<f64>,
    pub c: Vec<f64>,
    pub v: Vec<f64>,
    #[serde(rename = "nextTime", skip_serializing_if = "Option::is_none")]
    pub next_time: Option<u64>,
}

/// What the last day did to a token
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize)]
pub struct Day {
    /// The coins its trades moved, in sompi
    pub volume: u64,
    pub trades: usize,
    /// The price a day ago: the one the newest trade before it left, or the one the token's
    /// first trade found
    pub price_then: Option<f64>,
}

/// The moves of one market, oldest first
#[derive(Default)]
struct Line {
    moves: Vec<Move>,
    /// Their transactions: a move read off the chain a second time is known by it
    ids: HashSet<String>,
}

/// Every move of every market, oldest first, in memory and in a file that is only added to
pub struct Book {
    file: PathBuf,
    moves: HashMap<String, Line>,
}

/// The start of the stretch of `seconds` that a moment is in
fn start_of(moment: u64, seconds: u64) -> u64 {
    moment.checked_div(seconds).unwrap_or(0).saturating_mul(seconds)
}

impl Book {
    /// Opens the book in a folder. A line that does not read (a write that a stop cut short) is
    /// left out: the chain has it to be read again.
    pub fn open(dir: &Path) -> io::Result<Self> {
        fs::create_dir_all(dir)?;
        let file = dir.join("moves.jsonl");
        let mut moves: HashMap<String, Line> = HashMap::new();
        match fs::read_to_string(&file) {
            Ok(text) => {
                for one in text.lines().filter_map(|line| serde_json::from_str::<Move>(line).ok()) {
                    let line = moves.entry(one.token.clone()).or_default();
                    if line.ids.insert(one.id.clone()) {
                        line.moves.push(one);
                    }
                }
            }
            Err(why) if why.kind() == io::ErrorKind::NotFound => {}
            Err(why) => return Err(why),
        }
        Ok(Self { file, moves })
    }

    pub fn is_empty(&self) -> bool {
        self.moves.is_empty()
    }

    /// Forgets everything: the chain is about to be read again from its start
    pub fn clear(&mut self) -> io::Result<()> {
        self.moves.clear();
        self.rewrite()
    }

    fn rewrite(&self) -> io::Result<()> {
        let mut all: Vec<&Move> = self.moves.values().flat_map(|line| &line.moves).collect();
        all.sort_by_key(|one| (one.daa_score, one.time));
        let mut text = String::new();
        for one in all {
            text.push_str(&serde_json::to_string(one).map_err(io::Error::other)?);
            text.push('\n');
        }
        let fresh = self.file.with_extension("jsonl.new");
        fs::write(&fresh, text)?;
        fs::rename(fresh, &self.file)
    }

    /// Writes a move down. One that begins on an earlier state than the newest left takes the
    /// place of everything written after that state.
    pub fn take(&mut self, one: Move) -> io::Result<Taken> {
        let Line { moves: line, ids } = self.moves.entry(one.token.clone()).or_default();
        if ids.contains(&one.id) {
            return Ok(Taken::Known);
        }
        let newest = line.len();
        // Where the state it begins on was left: after the newest move as a rule
        let follows =
            line.iter().rev().take(LOOKS_BACK).position(|known| known.after == one.before).map(|back| newest.saturating_sub(back));
        let begins = line
            .iter()
            .rev()
            .take(LOOKS_BACK)
            .position(|known| known.before == one.before)
            .map(|back| newest.saturating_sub(back).saturating_sub(1));
        let keep = match (follows, begins) {
            (Some(at), _) => at,
            // The first move the book had of this market was not kept by the chain either
            (None, Some(at)) => at,
            // A state the book never saw: nothing to judge by, it goes last
            (None, None) => newest,
        };
        let dropped = newest.saturating_sub(keep);
        for gone in line.drain(keep..) {
            ids.remove(&gone.id);
        }
        ids.insert(one.id.clone());
        line.push(one.clone());
        if dropped > 0 {
            self.rewrite()?;
            return Ok(Taken::Instead(dropped));
        }
        let mut file = fs::OpenOptions::new().create(true).append(true).open(&self.file)?;
        let mut text = serde_json::to_string(&one).map_err(io::Error::other)?;
        text.push('\n');
        file.write_all(text.as_bytes())?;
        Ok(Taken::Added)
    }

    fn line(&self, token: &str) -> &[Move] {
        self.moves.get(token).map_or(&[], |line| line.moves.as_slice())
    }

    /// A token's newest trades, newest first
    pub fn trades(&self, token: &str, most: usize) -> Vec<&Move> {
        self.line(token).iter().rev().filter(|one| one.is_trade()).take(most).collect()
    }

    /// When a token's first move was, if the book has one
    pub fn first_at(&self, token: &str) -> Option<u64> {
        self.line(token).first().map(|one| one.time)
    }

    /// What the day before `now` did to a token
    pub fn day(&self, token: &str, now: u64) -> Day {
        let since = now.saturating_sub(DAY);
        let line = self.line(token);
        let mut day = Day::default();
        for one in line.iter().filter(|one| one.is_trade()) {
            if one.time >= since {
                if day.trades == 0 && day.price_then.is_none() {
                    day.price_then = Some(one.price_before);
                }
                day.volume = day.volume.saturating_add(one.coins);
                day.trades = day.trades.saturating_add(1);
            } else {
                day.price_then = Some(one.price);
            }
        }
        day
    }

    /// The bars of `seconds` each from `from` to before `to` (seconds since 1970), or the last
    /// `countback` of them that end before `to`. A bar opens where the one before closed, so the
    /// line has no gaps in price; a stretch with no trade has no bar. Volume is whole coins.
    pub fn bars(&self, token: &str, seconds: u64, from: u64, to: u64, countback: Option<usize>) -> Bars {
        let mut bars = Bars { s: "ok", ..Bars::default() };
        if seconds == 0 || to == 0 {
            bars.s = "no_data";
            return bars;
        }
        let trades = || self.line(token).iter().filter(|one| one.is_trade() && one.time / 1000 < to);
        let span = |start: u64| {
            let first = start_of(start, seconds);
            let mut bars = Bars { s: "ok", ..Bars::default() };
            for trade in trades().filter(|one| one.time / 1000 >= first) {
                let at = start_of(trade.time / 1000, seconds);
                let coins = trade.coins as f64 / 100_000_000.0;
                match bars.t.last() {
                    Some(last) if *last == at => {
                        let i = bars.t.len().saturating_sub(1);
                        if let (Some(h), Some(l), Some(c), Some(v)) =
                            (bars.h.get_mut(i), bars.l.get_mut(i), bars.c.get_mut(i), bars.v.get_mut(i))
                        {
                            *h = h.max(trade.price);
                            *l = l.min(trade.price);
                            *c = trade.price;
                            *v += coins;
                        }
                    }
                    _ => {
                        // Each trade begins on the price the one before left, the first of all on the launch's
                        let open = trade.price_before;
                        bars.t.push(at);
                        bars.o.push(open);
                        bars.h.push(open.max(trade.price));
                        bars.l.push(open.min(trade.price));
                        bars.c.push(trade.price);
                        bars.v.push(coins);
                    }
                }
            }
            bars
        };
        bars = span(from);
        if countback.is_some_and(|count| bars.t.len() < count) {
            bars = span(0);
        }
        let keep = countback.unwrap_or(MOST_BARS).min(MOST_BARS);
        let over = bars.t.len().saturating_sub(keep);
        if over > 0 {
            bars.t.drain(..over);
            for prices in [&mut bars.o, &mut bars.h, &mut bars.l, &mut bars.c, &mut bars.v] {
                prices.drain(..over);
            }
        }
        if bars.t.is_empty() {
            // Nothing in the stretch asked for: where the newest trade before it is, if there is one
            bars.s = "no_data";
            bars.next_time = trades().rfind(|one| one.time / 1000 < from).map(|one| one.time / 1000);
        }
        bars
    }
}

/// How many seconds a bar of this name is
pub fn seconds_of(resolution: &str) -> Option<u64> {
    RESOLUTIONS.iter().find(|(name, _)| *name == resolution).map(|(_, seconds)| *seconds)
}

#[cfg(test)]
#[allow(clippy::arithmetic_side_effects)]
mod tests {
    use super::*;

    fn dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("dahba-reader-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        dir
    }

    /// A market that only counts: each move goes from one made-up state to the next
    fn step(id: &str, time: u64, before: Stands, after: Stands, side: Side, coins: u64) -> Move {
        let price = |stands: Stands| (stands.2 as f64 + 1000.0) / stands.0 as f64;
        Move {
            id: id.into(),
            token: "t".into(),
            time,
            daa_score: time / 100,
            side,
            tokens: after.0.abs_diff(before.0),
            coins,
            price_before: price(before),
            price: price(after),
            before,
            after,
        }
    }

    const A: Stands = (1000, 0, 100);
    const B: Stands = (900, 1, 220);
    const C: Stands = (800, 2, 360);
    const D: Stands = (850, 3, 300);

    #[test]
    fn a_move_is_written_once_and_read_back() {
        let dir = dir("once");
        let mut book = Book::open(&dir).unwrap();
        assert_eq!(book.take(step("a", 1_000, A, B, Side::Buy, 120)).unwrap(), Taken::Added);
        assert_eq!(book.take(step("b", 2_000, B, C, Side::Buy, 140)).unwrap(), Taken::Added);
        assert_eq!(book.take(step("b", 2_000, B, C, Side::Buy, 140)).unwrap(), Taken::Known);
        let again = Book::open(&dir).unwrap();
        assert_eq!(again.trades("t", 10).iter().map(|one| one.id.as_str()).collect::<Vec<_>>(), ["b", "a"]);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn a_move_the_chain_did_not_keep_gives_way_to_the_one_that_came_instead() {
        let dir = dir("instead");
        let mut book = Book::open(&dir).unwrap();
        book.take(step("a", 1_000, A, B, Side::Buy, 120)).unwrap();
        book.take(step("b", 2_000, B, C, Side::Buy, 140)).unwrap();
        // Another trade on the state that "b" was built on: "b" left the chain
        assert_eq!(book.take(step("c", 2_500, B, D, Side::Buy, 80)).unwrap(), Taken::Instead(1));
        assert_eq!(book.trades("t", 10).iter().map(|one| one.id.as_str()).collect::<Vec<_>>(), ["c", "a"]);
        // And one on the state the very first was built on: nothing before it stays
        assert_eq!(book.take(step("d", 3_000, A, C, Side::Buy, 260)).unwrap(), Taken::Instead(2));
        let again = Book::open(&dir).unwrap();
        assert_eq!(again.trades("t", 10).iter().map(|one| one.id.as_str()).collect::<Vec<_>>(), ["d"]);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn a_payout_is_kept_in_the_line_and_is_no_trade() {
        let dir = dir("payout");
        let mut book = Book::open(&dir).unwrap();
        book.take(step("a", 1_000, A, B, Side::Buy, 120)).unwrap();
        let paid: Stands = (900, 0, 219);
        book.take(step("p", 1_500, B, paid, Side::Other, 0)).unwrap();
        assert_eq!(book.take(step("b", 2_000, paid, C, Side::Buy, 141)).unwrap(), Taken::Added);
        assert_eq!(book.trades("t", 10).len(), 2);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn bars_open_where_the_trade_before_left_the_price() {
        let dir = dir("bars");
        let mut book = Book::open(&dir).unwrap();
        book.take(step("a", 60_000, A, B, Side::Buy, 120 * 100_000_000)).unwrap();
        book.take(step("b", 70_000, B, C, Side::Buy, 140 * 100_000_000)).unwrap();
        book.take(step("c", 200_000, C, D, Side::Sell, 60 * 100_000_000)).unwrap();
        let bars = book.bars("t", 60, 0, 1_000, None);
        assert_eq!(bars.s, "ok");
        assert_eq!(bars.t, [60, 180]);
        let price = |stands: Stands| (stands.2 as f64 + 1000.0) / stands.0 as f64;
        assert_eq!(bars.o, [price(A), price(C)]);
        assert_eq!(bars.c, [price(C), price(D)]);
        assert_eq!(bars.v, [260.0, 60.0]);
        // The last one alone, counted back
        assert_eq!(book.bars("t", 60, 900, 1_000, Some(1)).t, [180]);
        // A stretch with nothing in it names the newest trade before it
        let none = book.bars("t", 60, 500, 600, None);
        assert_eq!((none.s, none.next_time), ("no_data", Some(200)));
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn a_day_counts_its_own_trades_and_names_the_price_before_them() {
        let dir = dir("day");
        let mut book = Book::open(&dir).unwrap();
        let now = 10 * DAY;
        book.take(step("a", now - 2 * DAY, A, B, Side::Buy, 120)).unwrap();
        book.take(step("b", now - 1_000, B, C, Side::Buy, 140)).unwrap();
        book.take(step("c", now - 500, C, D, Side::Sell, 60)).unwrap();
        let day = book.day("t", now);
        let price = |stands: Stands| (stands.2 as f64 + 1000.0) / stands.0 as f64;
        assert_eq!((day.volume, day.trades, day.price_then), (200, 2, Some(price(B))));
        // A token younger than a day: the price its first trade found
        let young = Book::open(&dir.join("young")).unwrap();
        assert_eq!(young.day("t", now).price_then, None);
        let _ = fs::remove_dir_all(dir);
    }
}
