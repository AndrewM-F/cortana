"""Health check shared by the runtime installer and its native command owner."""

import importlib
import importlib.metadata
import json
import sys


def main() -> None:
    torch = importlib.import_module("torch")
    importlib.import_module("sentence_transformers")
    sys.path.insert(0, sys.argv[2])
    importlib.import_module("cortana.model_runtime")
    importlib.import_module("cortana.mlx_runtime")
    print(
        json.dumps(
            {
                "python": ".".join(map(str, sys.version_info[:3])),
                "packages": {
                    name: importlib.metadata.version(name) for name in json.loads(sys.argv[1])
                },
                "cuda_available": torch.cuda.is_available(),
                "cuda": torch.version.cuda,
                "hip": torch.version.hip,
            }
        )
    )


if __name__ == "__main__":
    main()
