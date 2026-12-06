use clap::Parser;
use log::LevelFilter;

use crate::Error;

#[derive(Parser, Debug)]
#[clap(name = "dahba-miner", version, about = "A graphics-card and processor miner for Dahba", term_width = 0)]
pub struct Opt {
    #[clap(short, long, help = "Enable debug logging level")]
    pub debug: bool,
    #[clap(
        short = 'a',
        long = "mining-address",
        help = "Where the rewards go: the wallet's mining key (dahbamine1...) or one of its private addresses"
    )]
    pub mining_address: String,
    #[clap(
        short = 's',
        long = "pool",
        default_value = "127.0.0.1:5555",
        help = "The pool bridge (stratum-bridge) to take work from, as host:port"
    )]
    pub pool_address: String,
    #[clap(short = 't', long = "threads", help = "Amount of CPU miner threads to launch [default: 0]")]
    pub num_threads: Option<u16>,
}

impl Opt {
    pub fn process(&mut self) -> Result<(), Error> {
        if let Some((schema, address)) = self.pool_address.split_once("://") {
            if schema != "stratum+tcp" {
                return Err(format!("dahba-miner takes its work from a pool bridge (stratum+tcp://), not {}://", schema).into());
            }
            self.pool_address = address.to_string();
        }
        if !self.pool_address.contains(':') {
            self.pool_address = format!("{}:5555", self.pool_address);
        }
        log::info!("pool bridge: {}", self.pool_address);

        if self.num_threads.is_none() {
            self.num_threads = Some(0);
        }
        Ok(())
    }

    pub fn log_level(&self) -> LevelFilter {
        if self.debug {
            LevelFilter::Debug
        } else {
            LevelFilter::Info
        }
    }
}
