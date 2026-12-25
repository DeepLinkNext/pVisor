#!/usr/bin/env bash
set -euo pipefail

postconf -e \
    'myhostname = mail.local.edu' \
    'mydestination = local.edu, mail.local.edu, localhost' \
    'myorigin = local.edu' \
    'inet_interfaces = loopback-only' \
    'inet_protocols = ipv4' \
    'mynetworks = 127.0.0.0/8' \
    'relay_domains =' \
    'smtpd_relay_restrictions = reject_unauth_destination' \
    'default_transport = error:non-local delivery disabled' \
    'relay_transport = error:relay disabled' \
    'mail_spool_directory = /var/mail' \
    'recipient_delimiter = +' \
    'transport_maps = hash:/etc/postfix/transport' \
    'local_recipient_maps = proxy:unix:passwd.byname $alias_maps $transport_maps'

install -d -o list -g list /var/lib/mailman3/reading-group
cat > /etc/mailman3/mailman.cfg <<'CFG'
[mailman]
site_owner: postmaster@local.edu
layout: local

[paths.local]
bin_dir: /usr/lib/mailman3/bin
var_dir: /var/lib/mailman3/reading-group

[runner.rest]
start: no

[mta]
incoming: mailman.mta.postfix.LMTP
lmtp_host: 127.0.0.1
lmtp_port: 8024
smtp_host: 127.0.0.1
smtp_port: 25
CFG

runuser -u list -- /usr/bin/python3 - > /etc/postfix/transport <<'PY'
from mailman.app.lifecycle import create_list
from mailman.config import config
from mailman.core.initialize import initialize
from mailman.database.transaction import transaction
from mailman.interfaces.action import Action
from mailman.interfaces.domain import IDomainManager
from mailman.interfaces.mailinglist import SubscriptionPolicy
from mailman.interfaces.mta import IMailTransportAgentAliases
from zope.component import getUtility

initialize("/etc/mailman3/mailman.cfg")
with transaction():
    getUtility(IDomainManager).add("local.edu")
    group = create_list("reading-group@local.edu")
    # Mailman verifies new addresses even when no moderator approval is required.
    group.subscription_policy = SubscriptionPolicy.open
    group.unsubscription_policy = SubscriptionPolicy.confirm
    group.default_member_action = Action.accept
    for address in getUtility(IMailTransportAgentAliases).aliases(group):
        print(f"{address} lmtp:[{config.mta.lmtp_host}]:{config.mta.lmtp_port}")
PY
postmap /etc/postfix/transport

mailman=(runuser -u list -- /usr/bin/mailman -C /etc/mailman3/mailman.cfg)
postfix start
trap 'postfix stop' EXIT
"${mailman[@]}" start
trap '"${mailman[@]}" stop; postfix stop' EXIT

/usr/bin/python3 - <<'PY'
from smtplib import LMTP, SMTP
from time import monotonic, sleep

for client, port in [(SMTP, 25), (LMTP, 8024)]:
    deadline = monotonic() + 90
    while True:
        try:
            with client("127.0.0.1", port, timeout=5) as server:
                assert server.noop()[0] == 250
            break
        except ConnectionRefusedError:
            if monotonic() >= deadline:
                raise
            sleep(0.25)
PY
/usr/bin/python3 -I -m pytest -v -p no:cacheprovider /inputs/test_outputs.py
