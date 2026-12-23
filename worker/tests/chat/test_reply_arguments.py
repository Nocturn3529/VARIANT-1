"""Exercise peer argument compatibility on two disposable chat inboxes."""

from tests.host.test_host import finish, native_session, provider, running, submit, worker_reply
from tests.integrations.test_peer_updates import new_chat, pytestmark, request, select


def test_old_kind_cannot_become_a_new_request_id(tmp_path, provider):
    with running(tmp_path, mode="native") as host, host.ws() as sender:
        first = native_session(sender)
        second = new_chat(sender, "recipient")
        select(sender, first)
        sent, _ = request(sender, "send", first, "paper", peer_id="chat:" + second,
                          message_kind="notice", text="local note")
        assert sent["ok"]
        select(sender, second)
        msg, _ = request(sender, "inbox", second, "read")
        [row] = msg["result"]["messages"]
        provider.tool = {"category": "operate", "code": f"""
note = "{row['message_id']}"
peer = "chat:{first}"
def must_refuse(op, *args):
    try:
        op(*args)
    except Exception:
        return
    raise AssertionError('ambiguous message accepted')

incoming, = peers.inbox(direction='incoming')['messages']
assert incoming.id == note
target = peers.get(peer)
for kind in ('notice', 'request', 'result'):
    must_refuse(peers.reply, note, 'ambiguous', kind)
    must_refuse(incoming.reply, 'ambiguous', kind)
for mode in ('steer', 'follow_up'):
    must_refuse(target.send, 'ambiguous', 'notice', mode)
must_refuse(peers.reply, note, 'ambiguous', 'notice', 'result')
must_refuse(peers.reply, note, 'ambiguous', 'result', 'notice')
must_refuse(peers.reply, note, 'ambiguous', 'notice', 'old-id')
must_refuse(peers.send, peer, 'ambiguous', note, 'notice', 'follow_up', 'old-id')

one = peers.reply(note, 'explicit', request_id='new-1', message_kind='notice')
assert peers.reply(note, 'explicit', 'new-1', 'notice').id == one.id
peers.reply(note, 'normal', 'new-2')
peers.reply(note, 'same', request_id='notice', message_kind='notice')
peers.send(peer, 'separate', message_kind='notice', request_id='result')
target.send(text='named', message_kind='notice', request_id='new-3')
target.send(text='same delivery', message_kind='result', request_id='follow_up', delivery='follow_up')
typed = incoming.reply(text='named reply', request_id='request')
assert peers.inspect_request('request').id == typed.id
peers.send(peer, 'separate root', message_kind='result', request_id='steer')
assert peers.inspect_request(request_id='new-1').id == one.id
print('verified')
"""}
        submit(sender, second, "respond", "reply")
        finish(sender, second, "respond")
        result = worker_reply(provider)
        select(sender, first)
        inbox, _ = request(sender, "inbox", first, "read-origin")
        assert result["status"] == "ok" and result["text"].strip() == "verified", result["text"]
        rows = inbox["result"]["messages"]
        assert [(r["message_kind"], r["request_id"]) for r in rows] == [
            ("notice", "new-1"), ("result", "new-2"), ("notice", "notice"), ("notice", "result"),
            ("notice", "new-3"), ("result", "follow_up"), ("result", "request"), ("result", "steer"),
        ]
        host.shutdown()
