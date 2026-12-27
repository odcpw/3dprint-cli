#!/usr/bin/env python3
from pathlib import Path
import sys

skill = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(skill.parent / '_shared/scripts'))
from validate_public_skill import main

if __name__ == '__main__':
    sys.exit(main(skill))
