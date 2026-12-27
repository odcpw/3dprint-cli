"""Local paths for the optional print3d reference backend (MIT)."""
import os
from pathlib import Path
def default_jobs_dir():
    return Path(os.environ.get("PRINT3D_JOBS", Path.home() / "print3d" / "jobs"))
