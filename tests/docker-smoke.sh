#!/bin/sh
set -eu
./nyx-llm --help
python tests/docker_journey.py
python -m unittest discover -v -s tests
