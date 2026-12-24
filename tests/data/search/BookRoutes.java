package books;

// Only these application classes are packed in book-routes.jar. Reading route
// declarations must also work when the framework classes are absent.
@org.springframework.web.bind.annotation.RestController
@org.springframework.web.bind.annotation.RequestMapping(path = {"/v1", "/v2/"})
class BookRoutes {
  @org.springframework.web.bind.annotation.GetMapping({"/books/{id}", "items/{id}"})
  public String get(long id) { return ""; }

  @org.springframework.web.bind.annotation.RequestMapping(value = "save", method = {
    org.springframework.web.bind.annotation.RequestMethod.POST,
    org.springframework.web.bind.annotation.RequestMethod.PUT
  })
  public void save() {}
}

@jakarta.ws.rs.Path("catalog")
class Catalog {
  @jakarta.ws.rs.GET
  @jakarta.ws.rs.Path("{id}")
  public String get(long id) { return ""; }

  @jakarta.ws.rs.POST
  public void create() {}
}

@jakarta.servlet.annotation.WebServlet({"/read", "/download"})
class BookServlet extends jakarta.servlet.http.HttpServlet {}

@javax.servlet.annotation.WebFilter(servletNames = "books.BookServlet", dispatcherTypes = {
  javax.servlet.DispatcherType.REQUEST, javax.servlet.DispatcherType.ASYNC
})
class BookFilter implements javax.servlet.Filter {
  public void doFilter(javax.servlet.ServletRequest request, javax.servlet.ServletResponse response,
                       javax.servlet.FilterChain chain) {}
}

@org.apache.struts2.convention.annotation.Namespace("/library")
class BookAction {
  @org.apache.struts2.convention.annotation.Actions({
    @org.apache.struts2.convention.annotation.Action("open"),
    @org.apache.struts2.convention.annotation.Action("read")
  })
  public String index() { return "success"; }
}

@io.micronaut.http.annotation.Controller("/store")
class BookStore {
  @io.micronaut.http.annotation.Get("/inventory")
  public int size() { return 1; }
}

@jakarta.websocket.server.ServerEndpoint("/updates/{id}")
class Updates {}
