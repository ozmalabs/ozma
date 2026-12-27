"""Bind a trusted Display IR ActionRef to existing intent fulfilment."""
from .intent_fulfillment import Intent, Result, Status, fulfill


class IntentAction:
    """Host registration only. Never construct from an incoming Display event."""

    def __init__(self, ref, intents, declarations, handlers, *, granted, permitted):
        params = ref.get('params')
        if not isinstance(params, dict) or set(params) != {'intent'} or not isinstance(params['intent'], str):
            raise ValueError('Expected one static intent reference')
        self.intent = intents.get(params['intent'])
        if not isinstance(self.intent, Intent):
            raise ValueError('Unknown intent')
        self.key = ref.get('key')
        self.number = ref.get('action_id')
        self.label = ref.get('label') or self.key
        permissions = ref.get('permissions', [])
        if (not isinstance(self.key,str) or not self.key.strip() or not isinstance(self.label,str)
                or type(self.number) is not int or not 0 < self.number <= 0xffffffff
                or not isinstance(permissions,list) or not all(isinstance(p,str) and p.strip() for p in permissions)):
            raise ValueError('Invalid compiled ActionRef')
        self.permissions = tuple(permissions)
        self.declarations = tuple(declarations)
        self.handlers = dict(handlers)
        self.granted, self.permitted = granted, permitted

    def allowed(self, seat):
        return all(self.granted(seat,p) is True for p in self.permissions)

    def definition(self):
        return dict(key=self.key,id=self.number,label=self.label,permissions=list(self.permissions),params_schema={})

    async def invoke(self, seat, current):
        def admitted(item):
            return current() and self.allowed(seat) and self.permitted(seat,item) is True

        async def handle(item):
            if not admitted(item):
                return Result(Status.REJECTED, 'Interaction changed before dispatch.')
            try:
                result = await self.handlers[item.operation](item)
            except Exception:
                return Result(Status.UNKNOWN, 'Provider outcome unknown.')
            if not isinstance(result,Result):
                return Result(Status.UNKNOWN, 'Invalid provider response.')
            return result

        return await fulfill(self.intent,self.declarations,{op:handle for op in self.handlers},permitted=admitted)
