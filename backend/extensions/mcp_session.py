"""Cancellation propagation on the canonical MCP SDK session."""

import asyncio

from mcp import types
from mcp.client.session import ClientSession


class CancellableClientSession(ClientSession):
    async def send_request(self, request, result_type, *args, **kwargs):
        wire_id = self._request_id
        try:
            return await super().send_request(request, result_type, *args, **kwargs)
        except asyncio.CancelledError:
            if not isinstance(request.root, types.InitializeRequest):
                notification = types.ClientNotification(types.CancelledNotification(
                    params=types.CancelledNotificationParams(
                        requestId=wire_id, reason="Caller cancelled the pending request",
                    ),
                ))
                try:
                    await asyncio.shield(asyncio.wait_for(self.send_notification(notification), 2.0))
                except (Exception, asyncio.CancelledError):
                    pass
            raise
