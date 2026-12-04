"""potion-base-8M, the model AtticDB's semantic search loads: static token embeddings, mean pooled.

This is the spike's embedder, unchanged in output. It reads the safetensors file directly.
"""

from __future__ import annotations

import json
import struct
from pathlib import Path

import numpy as np
from tokenizers import Tokenizer


class Potion:
    """Callable on a list of texts. Returns an (n, dim) float32 array, each row L2 normalised.

    A text with no known tokens embeds as a zero row.
    """

    def __init__(self, model_dir: Path):
        model_dir = Path(model_dir)
        self.tok = Tokenizer.from_file(str(model_dir / "tokenizer.json"))
        raw = (model_dir / "model.safetensors").read_bytes()
        n = struct.unpack("<Q", raw[:8])[0]
        header = json.loads(raw[8:8 + n])
        _, meta = next((k, v) for k, v in header.items() if k != "__metadata__")
        if meta["dtype"] != "F32":
            raise ValueError(f"expected F32 embeddings in {model_dir}, got {meta['dtype']}")
        a, b = meta["data_offsets"]
        self.emb = np.frombuffer(raw[8 + n + a:8 + n + b], dtype=np.float32).reshape(meta["shape"])

    def __call__(self, texts: list[str]) -> np.ndarray:
        out = np.zeros((len(texts), self.emb.shape[1]), dtype=np.float32)
        for i, t in enumerate(texts):
            ids = [x for x in self.tok.encode(t, add_special_tokens=False).ids if x < len(self.emb)]
            if ids:
                v = self.emb[ids].mean(axis=0)
                out[i] = v / (np.linalg.norm(v) or 1)
        return out
