"""A trial can use saved preferences, but inherits no launcher's credential or project choice."""

import os
from pathlib import Path
import sys

import pytest

from tests.test_rust_host import BINARY, execution, native_session, running
from tests.test_rust_host_credential_access import MODEL_ONLY, OFF, read, save
from tests.test_rust_host_google import PROVIDER, _source
from tests.test_rust_host_onboarding import MODEL, PROVISION, SERVICE, fresh
from tests.test_rust_host_packaged import WORKER, bundle, copy_package
from tests.test_rust_host_provider_setup import config

pytestmark = pytest.mark.skipif(not BINARY, reason="requires the Rust host executable")


@pytest.mark.parametrize("packaged", [False, pytest.param(True, marks=pytest.mark.skipif(
    not WORKER, reason="requires a frozen CPython worker",
))])
def test_inherited_trial_provisioning_never_creates_a_key(tmp_path, fresh, packaged, request):
    if packaged:
        _, _, worker = request.getfixturevalue("bundle")
        copy_package(worker)
    key = tmp_path / "private/secretstore.key"
    fresh.update({MODEL: str(key), SERVICE: str(key), PROVISION: "1"})
    mode = "native" if packaged else "native-trial"
    with running(tmp_path, mode=mode, packaged_trial=packaged) as host, host.ws() as ws:
        native_session(ws)
        assert read(ws)["current"] == OFF
    assert not key.exists()
    assert not (key.parent / "secretstore.issued").exists()


@pytest.mark.skipif(os.name == "nt", reason="source OAuth client and private key fixture require Unix")
@pytest.mark.parametrize("override", [False, True])
def test_trial_uses_only_the_saved_profile_credential_choice(tmp_path, tmp_path_factory, fresh, override):
    from cryptography.fernet import Fernet

    with running(tmp_path, mode="native") as host, host.ws() as ws:
        native_session(ws)
        save(ws, read(ws), "create", MODEL_ONLY)
    receipt = tmp_path / "private/credential-access"
    original = receipt.read_bytes()
    if override:
        external = tmp_path_factory.mktemp("synthetic") / "key"
        external.write_bytes(Fernet.generate_key())
        external.chmod(0o600)
        fresh[SERVICE] = str(external)
    _source(tmp_path, fresh)
    with running(tmp_path, mode="native-trial") as host, host.ws() as ws:
        native_session(ws)
        access = read(ws)
        assert access["current"] == access["saved"] == MODEL_ONLY
        assert not config(ws)["oauth_by_provider"].get(PROVIDER, {}).get("google_pkce")
    assert receipt.read_bytes() == original


def test_trial_process_uses_copy_instead_of_inherited_project(tmp_path, fresh):
    project = tmp_path / "other"
    project.mkdir()
    fresh["VARIANT1_PROJECT_ROOT"] = str(project)
    with running(tmp_path, mode="native-trial") as host, host.ws() as ws:
        chat = native_session(ws)
        process = execution(ws, chat, "process:start", command=[sys.executable, "-I", "-B", "-c", "pass"])
        assert Path(process["recipe"]["cwd"]).samefile(tmp_path)
    assert not list(project.iterdir())
