use crate::{OnNews, Problem};

pub struct Running;

pub fn follow(_: &str, _: bool, on_news: OnNews) -> Running {
    on_news(Err(Problem::Missing));
    Running
}
