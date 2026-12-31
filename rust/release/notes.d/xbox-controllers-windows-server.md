# Windows
- **Controllers work in games on Windows Server.** Windows Server has no driver for Xbox One and Xbox Series controllers, so games didn’t see them ([nightjar#535](https://github.com/RamazanKara/nightjar/issues/535)). Automatic and co-op sessions now use Xbox 360 (works without focus) there, and the console tells you. If you chose one of the other two yourself, Home offers the change with one click.
- **You are told when games can’t see a controller.** On any Windows, Rubylight now checks that each virtual controller really arrives, and says why if it doesn’t.
