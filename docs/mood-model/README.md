# The model that reads the answer

`src/mood/model.bin` (1.1 MB) turns the answer to "How are you doing today?" into twelve feelings, or says that somebody is in danger. It runs in the browser, in well under a millisecond, and nothing leaves the computer.

It is made with these scripts, which need Python with `torch`, `numpy` and `safetensors`. They are not needed to build Sanderling.

1. `train.py` starts from the word vectors of [potion-base-2M](https://huggingface.co/minishlab/potion-base-2M) (MIT, The Minish Lab), cut to the words that people use for this, and trains on [GoEmotions](https://github.com/google-research/google-research/tree/master/goemotions) (Apache 2.0, Google) and on the sentences that `phrases.py` puts together.
2. `export.py` writes `model.bin`.

`check.py` and `check2.py` hold sentences that it was not trained with. They are also in `src/mood/check.txt`, where `cargo test` reads them. No sentence of somebody in danger may be missed there; `ALARMS` in `src/mood/classify.rs` holds the phrases that the model alone is not trusted with.
