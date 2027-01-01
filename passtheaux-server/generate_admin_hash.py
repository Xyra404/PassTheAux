#!/usr/bin/env python3
"""Generate an Argon2id hash for the PassTheAux admin account."""

import os
import sys
from getpass import getpass

from argon2.low_level import Type, hash_secret


def generate_phc(password: str) -> str:
    return hash_secret(
        secret=password.encode("utf-8"),
        salt=os.urandom(16),
        time_cost=3,
        memory_cost=65536,
        parallelism=1,
        hash_len=32,
        type=Type.ID,
        version=19,
    ).decode("ascii")


def main() -> int:
    password = getpass("Admin password: ")
    if not password:
        print("Password must not be empty.", file=sys.stderr)
        return 1

    confirmation = getpass("Confirm password: ")
    if password != confirmation:
        print("Passwords do not match.", file=sys.stderr)
        return 1

    phc = generate_phc(password)
    print("\nStandard Argon2id PHC hash:")
    print(phc)
    print("\nDocker Compose .env value:")
    print(f"ADMIN_PASSWORD_HASH={phc.replace('$', '$$')}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
