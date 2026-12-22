#!/bin/bash
set -euo pipefail
cd /app
cat > program.py <<'PY'
from pathlib import Path


def records(path, width):
    data = path.read_bytes()
    if len(data) % width:
        raise ValueError(f"Partial record in {path}")
    return [data[i:i + width] for i in range(0, len(data), width)]


def transfer():
    request = Path("src/INPUT.DAT").read_bytes()[:22]
    if not request:
        print("Error: Input file is empty")
        return
    buyer, seller, book = request[:4], request[4:8], request[8:12]
    amount = int(request[12:])
    accounts_path = Path("data/ACCOUNTS.DAT")
    books_path = Path("data/BOOKS.DAT")
    accounts = records(accounts_path, 34)
    books = records(books_path, 28)
    ids = {row[:4] for row in accounts}
    if not {buyer, seller} <= ids or not any(row[:4] == book and row[24:] == seller for row in books):
        print("Transaction failed due to validation errors")
        return

    for i, row in enumerate(accounts):
        if row[:4] in (buyer, seller):
            balance = int(row[24:])
            if row[:4] == buyer:
                balance = abs(balance - amount)
            if row[:4] == seller:
                balance += amount
            accounts[i] = row[:24] + b"%010d" % (balance % 10**10)
    accounts_path.write_bytes(b"".join(accounts))
    books_path.write_bytes(b"".join(row[:24] + buyer if row[:4] == book else row for row in books))
    with Path("data/TRANSACTIONS.DAT").open("ab") as log:
        log.write(book + b"%010d" % amount + seller + buyer)
    print("Transaction completed successfully")


transfer()
PY
python3 -I -m pytest -v -p no:cacheprovider /inputs/test_outputs.py
