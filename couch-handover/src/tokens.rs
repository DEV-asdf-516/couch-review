use clap::ValueEnum;

const LONGEST_WHITESPACE_RUN: usize = 4096;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, ValueEnum)]
pub enum Tokenizer {
    #[default]
    #[value(name = "o200k_base")]
    O200kBase,
}

impl Tokenizer {
    pub fn name(self) -> &'static str {
        match self {
            Self::O200kBase => "o200k_base",
        }
    }

    pub fn count(self, text: &str) -> usize {
        let encoding = match self {
            Self::O200kBase => tiktoken_rs::o200k_base_singleton(),
        };
        let mut total = 0;
        let mut start = 0;
        let mut run = 0;
        for (index, character) in text.char_indices() {
            if !character.is_whitespace() {
                run = 0;
                continue;
            }
            if run == LONGEST_WHITESPACE_RUN {
                total += encoding.count_ordinary(&text[start..index]);
                start = index;
                run = 0;
            }
            run += 1;
        }
        total + encoding.count_ordinary(&text[start..])
    }
}
