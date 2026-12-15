import * as UI from '@objectstack/spec/ui';

/**
 * Order Lab Appointment Views
 */
const orderLabAppointmentViews: UI.View = {
  // A views container is registered under the object it binds to: `object`
  // is its identity, so it declares no `name` or `label` of its own. The
  // label people see is the list view's, below.
  object: 'order_lab_appointment',
  list: {
    label: 'All Appointments',
    type: 'grid',
    columns: [
      { field: 'name' },
      { field: 'person' },
      { field: 'org' },
      { field: 'duty' },
      { field: 'valid_from' },
      { field: 'valid_to' },
      { field: 'is_current' },
      { field: 'source_doc' },
      { field: 'doc_date' },
    ],
    sort: [{ field: 'name', order: 'asc' }],
    pagination: { pageSize: 25 },
  },
};

export default orderLabAppointmentViews;
