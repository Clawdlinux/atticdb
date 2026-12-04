"""potion-base-8M embedder, copied from spike/truth_spike.py unchanged."""
import json, struct
from pathlib import Path

import numpy as np
from tokenizers import Tokenizer


class Embedder:
    """potion-base-8M: static token embeddings, mean pooled, L2 normalised."""
    def __init__(self, model_dir):
        self.tok = Tokenizer.from_file(str(Path(model_dir) / "tokenizer.json"))
        raw = (Path(model_dir) / "model.safetensors").read_bytes()
        n = struct.unpack("<Q", raw[:8])[0]
        header = json.loads(raw[8:8 + n])
        name, meta = next((k, v) for k, v in header.items() if k != "__metadata__")
        a, b = meta["data_offsets"]
        assert meta["dtype"] == "F32", meta["dtype"]
        self.emb = np.frombuffer(raw[8 + n + a:8 + n + b], dtype=np.float32).reshape(meta["shape"])

    def __call__(self, texts):
        out = np.zeros((len(texts), self.emb.shape[1]), dtype=np.float32)
        for i, t in enumerate(texts):
            ids = [x for x in self.tok.encode(t, add_special_tokens=False).ids if x < len(self.emb)]
            if ids:
                v = self.emb[ids].mean(axis=0)
                out[i] = v / (np.linalg.norm(v) or 1)
        return out
